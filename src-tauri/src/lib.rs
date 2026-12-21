use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{Emitter, Manager};
use ti_toolbox_core::{
    BuildValidationReport, ConversionReport, ConversionRequest, EnvironmentDiscovery,
    EnvironmentRequest, KeilEnvironmentDiscovery, KeilEnvironmentRequest, KeilSysConfigRequest,
    KeilSysConfigResult, ProjectInspection, ProjectKind,
};

/// 正在运行的构建：operationId -> 取消标志。
///
/// 校验跑在 `spawn_blocking` 的线程里，命令本身在等它返回，所以取消不可能走同一条调用链——
/// 只能由另一条命令去翻一个共享的标志位，构建线程在两次轮询之间读到它然后杀掉子进程。
#[derive(Default)]
struct BuildRegistry(Mutex<HashMap<String, Arc<AtomicBool>>>);

impl BuildRegistry {
    /// 锁只在增删查的一瞬间持有，从不跨越 await 或子进程等待，所以中毒的唯一可能是
    /// 持锁期间 panic；真出现了也不该让整个应用挂掉，兜底给一个空表继续跑。
    fn register(&self, operation_id: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut running) = self.0.lock() {
            running.insert(operation_id.to_string(), Arc::clone(&flag));
        }
        flag
    }

    fn finish(&self, operation_id: &str) {
        if let Ok(mut running) = self.0.lock() {
            running.remove(operation_id);
        }
    }

    fn cancel(&self, operation_id: &str) -> bool {
        let Ok(running) = self.0.lock() else {
            return false;
        };
        let Some(flag) = running.get(operation_id) else {
            return false;
        };
        flag.store(true, Ordering::SeqCst);
        true
    }
}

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

// 下面三个命令都要跑几秒到几十秒：一键配置连拉九次 reg.exe、解析工程要遍历整棵目录树、
// 转换要复制几百 MB 源码。Tauri 2 只把 async 命令交给 async_runtime，同步命令直接在主
// 线程上跑，宿主窗口的消息循环整段时间停摆——标题栏拖不动，Windows 会把它 ghost 成
// 「未响应」。和本文件里其余重活命令保持一致，统一走 spawn_blocking。
#[tauri::command]
async fn configure_keil_sysconfig(
    request: KeilSysConfigRequest,
) -> Result<KeilSysConfigResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ti_toolbox_core::configure_keil_sysconfig(&request)
    })
    .await
    .map_err(|error| format!("Keil 环境配置任务异常结束：{error}"))?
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
            // 便携版没法自动更新，只能把用户送到这里手动下载，见 is_portable_install。
            | "https://github.com/zuoliangyu/ti-toolbox/releases/latest"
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
    // 用 System32 的绝对路径而不是裸文件名：Rust 在 Windows 上会先搜「当前 exe 所在
    // 目录」再搜 PATH，而便携版常被解压到「下载」目录直接运行——同目录里放一个
    // rundll32.exe 就能在用户点链接时被执行。console_command 顺带避免闪黑框。
    ti_toolbox_core::console_command(ti_toolbox_core::system32("rundll32.exe"))
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法打开页面：{error}"))
}

#[tauri::command]
async fn inspect_project(
    project_path: String,
    project_kind: Option<ProjectKind>,
) -> Result<ProjectInspection, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ti_toolbox_core::inspect_project_as(Path::new(&project_path), project_kind)
    })
    .await
    .map_err(|error| format!("工程解析任务异常结束：{error}"))?
}

#[tauri::command]
async fn convert_project(request: ConversionRequest) -> Result<ConversionReport, String> {
    tauri::async_runtime::spawn_blocking(move || ti_toolbox_core::convert_project(&request))
        .await
        .map_err(|error| format!("工程转换任务异常结束：{error}"))?
}

#[tauri::command]
// 参数名是前端 IPC 契约；改成一次性请求对象会改变现有调用负载。
#[allow(clippy::too_many_arguments)]
async fn validate_project_build(
    app: tauri::AppHandle,
    project_path: String,
    project_kind: Option<ProjectKind>,
    ccs_path: String,
    keil_path: String,
    ccs_in_place: bool,
    search_depth: u8,
    operation_id: String,
) -> Result<BuildValidationReport, String> {
    let cancelled = app.state::<BuildRegistry>().register(&operation_id);
    let finished = operation_id.clone();
    let emitter = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        ti_toolbox_core::validate_project_build_with_progress(
            Path::new(&project_path),
            project_kind,
            Path::new(&ccs_path),
            Path::new(&keil_path),
            ccs_in_place,
            search_depth,
            |chunk| {
                let _ = emitter.emit("build-log", (operation_id.as_str(), chunk));
            },
            || cancelled.load(Ordering::SeqCst),
        )
    })
    .await;
    // 无论构建成功、失败还是线程直接崩了，标志位都要摘掉——留着的话，
    // 下一次恰好复用同一个 id 会被立刻取消，而且这张表会一直长下去。
    app.state::<BuildRegistry>().finish(&finished);
    result.map_err(|error| format!("构建验证任务异常结束：{error}"))?
}

/// 取消一次正在跑的构建验证。找不到对应的构建时返回 false（用户点得太晚，
/// 构建自己已经结束了），这不是错误，前端照常收尾即可。
#[tauri::command]
fn cancel_build(registry: tauri::State<'_, BuildRegistry>, operation_id: String) -> bool {
    registry.cancel(&operation_id)
}

#[tauri::command]
async fn cleanup_validation_copy(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        ti_toolbox_core::cleanup_validation_copy(Path::new(&path))
    })
    .await
    .map_err(|error| format!("清理临时验证目录任务异常结束：{error}"))?
}

/// 判断当前这份程序是不是从便携版 zip 里解出来直接跑的。
///
/// 更新器下发的是 NSIS 安装包，装到的是安装路径而不是便携版所在的目录：便携版用户点了
/// 「立即更新」，结果是磁盘上多出一份装好的新版本，而他手上这个 exe 纹丝不动，
/// 下次打开还是旧版、还是提示有更新。所以便携版要提前拦下来，改为引导手动下载。
///
/// 判据是 exe 同级有没有 NSIS 生成的 `uninstall.exe`——便携版 zip 里只有 exe 一个文件。
/// 万一判错，方向也是「让装过的用户去手动下载」，不会把便携版推进那个死循环。
#[tauri::command]
fn is_portable_install() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(directory) = exe.parent() else {
        return false;
    };
    !directory.join("uninstall.exe").is_file()
}

/// CSP 的取舍记在这里——tauri.conf.json 是 JSON，放不下注释，而且 tauri-build 会
/// 拒绝 `_comment` 之类的额外字段（实测报 `unknown field`，直接构建失败）。
///
/// 这个 WebView 能调 `configure_keil_sysconfig`（写 HKCU + 改 SDK 文件）、
/// `validate_project_build`（拉子进程）和 `open_external_link`，所以即便前端目前
/// 没有可用的注入点（唯一的 innerHTML 是静态模板，动态内容一律走 textContent），
/// 也该有一层纵深防御，而不是把 csp 留成 null。
///
/// 几个不能再收紧的地方：
/// - `style-src` 需要 `'unsafe-inline'`：分隔条宽度是通过内联 style 写 CSS 变量设的。
/// - `connect-src` 里的 `ipc:` 和 `http://ipc.localhost` 是 Tauri 2 的 IPC 通道，
///   去掉应用直接起不来。
/// - devCsp 额外放行 `ws://localhost:1420`，否则 vite 的 HMR 连不上；
///   dev 下还要 `script-src 'unsafe-inline'`，因为 vite 会注入内联脚本。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(BuildRegistry::default())
        .invoke_handler(tauri::generate_handler![
            discover_environment,
            discover_keil_environment,
            configure_keil_sysconfig,
            open_external_link,
            inspect_project,
            convert_project,
            validate_project_build,
            cancel_build,
            cleanup_validation_copy,
            is_portable_install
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
            "https://github.com/zuoliangyu/ti-toolbox/releases/latest",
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
            // 白名单条目的近似变体：白名单里有 `/releases/latest`，这两条都不该沾光。
            "https://github.com/zuoliangyu/ti-toolbox/releases",
            "https://github.com/zuoliangyu/ti-toolbox/releases/latest/download/x.exe",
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
