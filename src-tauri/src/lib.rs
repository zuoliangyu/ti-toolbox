use std::{path::Path, process::Command};
use tauri::Emitter;
use ti_toolbox_core::{
    BuildValidationReport, ConversionReport, ConversionRequest, EnvironmentDiscovery,
    EnvironmentRequest, KeilEnvironmentDiscovery, KeilEnvironmentRequest, KeilSysConfigRequest,
    KeilSysConfigResult, ProjectInspection,
};

#[tauri::command]
async fn discover_environment(request: EnvironmentRequest) -> Result<EnvironmentDiscovery, String> {
    tauri::async_runtime::spawn_blocking(move || ti_toolbox_core::discover_environment(&request))
        .await
        .map_err(|error| format!("环境自动检测任务异常结束：{error}"))?
}

#[tauri::command]
async fn discover_keil_environment(
    request: KeilEnvironmentRequest,
) -> Result<KeilEnvironmentDiscovery, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ti_toolbox_core::discover_keil_environment(&request)
    })
    .await
    .map_err(|error| format!("Keil 环境自动检测任务异常结束：{error}"))?
}

#[tauri::command]
fn configure_keil_sysconfig(request: KeilSysConfigRequest) -> Result<KeilSysConfigResult, String> {
    ti_toolbox_core::configure_keil_sysconfig(&request)
}

/// Pack 下载页的地址不是常量：`?q={device}` 里的芯片型号来自 .cproject，
/// `{pack_name}-texasinstruments/boards/` 里的包名来自磁盘上的 pack 文件名——
/// 两者都出自不受信任的输入，会原样进到传给 rundll32 的命令行里。
///
/// 所以前缀之后只放行 URL 里本就合法的字符，挡掉空格、引号、反斜杠和非 ASCII：
/// rundll32 解析命令行的方式并不遵循常规规则，不值得赌它会怎么切分。
fn is_url_safe_tail(tail: &str) -> bool {
    tail.len() <= 512
        && tail
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&byte))
}

/// 传给 `rundll32 url.dll,FileProtocolHandler` 的地址来自前端，所以这里是白名单而非黑名单。
///
/// 前缀项 `https://www.keil.arm.com/packs/` 之所以能安全地带前缀，是因为主机名在前缀里
/// 就已经闭合（第一个 `/` 之后就不再是 authority），`.../packs/@evil.com` 这类改写主机的
/// 技巧无效；剩下的风险由 [`is_url_safe_tail`] 兜住。
fn is_allowed_external_link(url: &str) -> bool {
    if let Some(tail) = url.strip_prefix("https://www.keil.arm.com/packs/") {
        return is_url_safe_tail(tail);
    }
    matches!(
        url,
        "https://space.bilibili.com/27619688"
            | "https://github.com/zuoliangyu/ti-toolbox"
            | "https://www.bilibili.com/video/BV1uB376hEBL/"
            | "https://v.douyin.com/hlehfwTYdcM/"
            | "https://my.feishu.cn/wiki/W2SXwSM0YiE7WykFMSlcrPqCnMg?from=from_copylink"
    )
}

#[tauri::command]
fn open_external_link(url: String) -> Result<(), String> {
    if !is_allowed_external_link(&url) {
        return Err("只允许打开预设页面".into());
    }
    Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法打开页面：{error}"))
}

#[tauri::command]
fn inspect_project(project_path: String) -> Result<ProjectInspection, String> {
    ti_toolbox_core::inspect_project(Path::new(&project_path))
}

#[tauri::command]
fn convert_project(request: ConversionRequest) -> Result<ConversionReport, String> {
    ti_toolbox_core::convert_project(&request)
}

#[tauri::command]
async fn validate_project_build(
    app: tauri::AppHandle,
    project_path: String,
    ccs_path: String,
    keil_path: String,
    ccs_in_place: bool,
    search_depth: u8,
    operation_id: String,
) -> Result<BuildValidationReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ti_toolbox_core::validate_project_build_with_progress(
            Path::new(&project_path),
            Path::new(&ccs_path),
            Path::new(&keil_path),
            ccs_in_place,
            search_depth,
            |chunk| {
                let _ = app.emit("build-log", (operation_id.as_str(), chunk));
            },
        )
    })
    .await
    .map_err(|error| format!("构建验证任务异常结束：{error}"))?
}

#[tauri::command]
fn cleanup_validation_copy(path: String) -> Result<(), String> {
    ti_toolbox_core::cleanup_validation_copy(Path::new(&path))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            discover_environment,
            discover_keil_environment,
            configure_keil_sysconfig,
            open_external_link,
            inspect_project,
            convert_project,
            validate_project_build,
            cleanup_validation_copy
        ])
        .run(tauri::generate_context!())
        .expect("启动 TI工具箱 失败");
}

#[cfg(test)]
mod tests {
    use super::is_allowed_external_link;

    #[test]
    fn allows_exactly_the_preset_pages() {
        for url in [
            "https://space.bilibili.com/27619688",
            "https://github.com/zuoliangyu/ti-toolbox",
            "https://www.bilibili.com/video/BV1uB376hEBL/",
            "https://v.douyin.com/hlehfwTYdcM/",
            "https://my.feishu.cn/wiki/W2SXwSM0YiE7WykFMSlcrPqCnMg?from=from_copylink",
        ] {
            assert!(is_allowed_external_link(url), "{url} 应当被允许");
        }
    }

    #[test]
    fn allows_the_keil_pack_search_prefix() {
        assert!(is_allowed_external_link(
            "https://www.keil.arm.com/packs/?q=MSPM0"
        ));
        assert!(is_allowed_external_link(
            "https://www.keil.arm.com/packs/mspm0g1x0x_g3x0x_dfp-texasinstruments/versions/"
        ));
    }

    #[test]
    fn rejects_everything_outside_the_whitelist() {
        for url in [
            // 主机改写的经典手法：前缀里主机名已经闭合，这些都不该通过。
            "https://www.keil.arm.com.evil.com/packs/",
            "https://www.keil.arm.com/packs@evil.com/",
            "https://evil.com/https://www.keil.arm.com/packs/",
            // 协议降级 / 换协议。
            "http://www.keil.arm.com/packs/",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            // 白名单条目的近似变体。
            "https://github.com/zuoliangyu/ti-toolbox/releases",
            "https://space.bilibili.com/27619688/dynamic",
            // rundll32 参数注入的尝试。
            "https://www.keil.arm.com/packs/\" C:\\Windows\\System32\\calc.exe",
            "",
        ] {
            assert!(!is_allowed_external_link(url), "{url} 不应当被允许");
        }
    }

    /// 前缀白名单是最容易被无意放宽的一项，这里钉住它的确切形状：
    /// 必须一路含到主机后的第一个路径段，少一个字符都会把整个域名放开。
    #[test]
    fn the_prefix_entry_closes_the_host() {
        assert!(!is_allowed_external_link("https://www.keil.arm.com/"));
        assert!(!is_allowed_external_link(
            "https://www.keil.arm.com/boards/"
        ));
    }

    /// 前缀之后那一截是从 .cproject 的芯片型号和磁盘上的 pack 文件名拼出来的，
    /// 所以要按「不可信输入」对待：只放行 URL 字符集。
    #[test]
    fn the_prefix_tail_only_accepts_url_characters() {
        for url in [
            "https://www.keil.arm.com/packs/?q=MSPM0G3507",
            "https://www.keil.arm.com/packs/mspm0g1x0x_g3x0x_dfp-texasinstruments/boards/",
        ] {
            assert!(
                is_allowed_external_link(url),
                "{url} 是程序自己会生成的地址"
            );
        }

        for tail in [
            "?q=MSPM0\" C:\\Windows\\System32\\calc.exe", // 引号 + 空格
            "?q=A B",                                     // 裸空格
            "?q=A\tB",                                    // 制表符
            "?q=A\nB",                                    // 换行
            "?q=A\\..\\evil",                             // 反斜杠
            "?q=芯片",                                    // 非 ASCII
            "?q=A\0B",                                    // NUL
        ] {
            let url = format!("https://www.keil.arm.com/packs/{tail}");
            assert!(!is_allowed_external_link(&url), "{url:?} 不应当被允许");
        }

        // 长度上限：芯片型号再长也就十几个字符，超出的只可能是构造出来的。
        let long = format!("https://www.keil.arm.com/packs/?q={}", "A".repeat(513));
        assert!(!is_allowed_external_link(&long));
    }
}
