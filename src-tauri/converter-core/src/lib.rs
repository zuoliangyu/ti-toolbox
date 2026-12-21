mod platform;
mod types;
mod walk;
mod xml;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Read},
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};
use xmltree::{Element, XMLNode};

// glob 导入而不是逐个列出：测试模块用的是 `use super::*`，只有把这些名字带进
// crate 根的作用域，那 2000 行测试才不用逐条改 import。
use platform::*;
pub use platform::{console_command, system32};
use walk::*;
use xml::*;

// 类型是这个 crate 的公开契约，原样 re-export 出去——调用方（src-tauri 和
// tests/public_api.rs）仍然从 crate 根 use，不受内部拆分影响。
pub use types::*;

struct PackCandidate {
    path: PathBuf,
    name: String,
    version: String,
    installed: bool,
}

struct CommandResult {
    status: ExitStatus,
    log: String,
}

/// 搜索层级直接决定要遍历多少目录：4 级足够覆盖常见安装布局，再深下去在
/// `C:\Program Files` 这类目录上会退化成全盘扫描。所有接受该参数的入口都走这里，
/// 免得某个入口漏掉校验、把一个越界的值直接喂给目录遍历。
const MAX_SEARCH_DEPTH: u8 = 4;

fn check_search_depth(depth: u8) -> Result<(), String> {
    (depth <= MAX_SEARCH_DEPTH)
        .then_some(())
        .ok_or_else(|| format!("工具目录搜索层级只能是 0–{MAX_SEARCH_DEPTH}"))
}

pub fn discover_environment(request: &EnvironmentRequest) -> Result<EnvironmentDiscovery, String> {
    check_search_depth(request.search_depth)?;
    let inspection = inspect_project_as(Path::new(&request.project_path), request.project_kind)?;
    let mut warnings = Vec::new();

    let sdk = discover_sdk(&request.sdk_path);
    let sdk_version = sdk.as_ref().and_then(|path| validate_sdk(path).ok());
    if sdk.is_none() {
        warnings.push("未找到 MSPM0 SDK；转换前需要手动选择".into());
    }

    // 只扫一次：既用来挑当前这套，也用来渲染多版本切换的下拉框。
    let ccs_installations = list_ccs_installations();
    let ccs = discover_ccs(&request.ccs_path, request.search_depth, &ccs_installations);
    if ccs.is_none() {
        warnings.push(if inspection.kind == ProjectKind::Ccs {
            "未找到 CCS；CCS → Keil 转换前必须通过严格构建验证".into()
        } else {
            "未找到 CCS；仍可生成目标工程，但不能执行目标构建验证".into()
        });
    }
    let keil = discover_keil(&request.keil_path, request.search_depth);
    if keil.is_none() {
        warnings.push(if inspection.kind == ProjectKind::Keil {
            "未找到 Keil；仍可转换，但不能执行源工程构建验证".into()
        } else {
            "未找到 Keil；仍可生成目标工程，但不能执行目标构建验证".into()
        });
    }

    let pack = if inspection.kind == ProjectKind::Ccs {
        discover_pack(&request.pack_path, keil.as_deref(), &inspection.device)
    } else {
        None
    };
    if inspection.kind == ProjectKind::Ccs && pack.is_none() {
        warnings.push(format!(
            "未找到支持 {} 的 Pack；请从 Keil 官网下载后手动选择",
            inspection.device
        ));
    }
    let pack_download_url = pack
        .as_ref()
        .map(|value| pack_download_url(&value.name))
        .or_else(|| {
            (inspection.kind == ProjectKind::Ccs)
                .then(|| format!("https://www.keil.arm.com/packs/?q={}", inspection.device))
        });

    let sysconfig = discover_sysconfig(
        &request.sysconfig_path,
        ccs.as_deref(),
        SysConfigNeed::Convert,
    );
    if sysconfig.is_none() {
        warnings
            .push("未找到 SysConfig；已有生成文件不受影响，但无法一键配置 Keil SysConfig".into());
    }

    let keil_root = keil
        .as_ref()
        .and_then(|path| path.parent().and_then(Path::parent).map(Path::to_path_buf));
    let ccs_root = ccs
        .as_ref()
        .and_then(|path| path.parent().and_then(Path::parent).map(Path::to_path_buf));
    Ok(EnvironmentDiscovery {
        project_kind: inspection.kind,
        device: inspection.device,
        sdk_path: sdk.as_ref().map(|path| path_text(path)),
        sdk_version,
        pack_path: pack.as_ref().map(|value| path_text(&value.path)),
        pack_name: pack.as_ref().map(|value| value.name.clone()),
        pack_version: pack.as_ref().map(|value| value.version.clone()),
        pack_installed: pack.as_ref().is_some_and(|value| value.installed),
        pack_download_url,
        ccs_path: ccs_root.as_ref().map(|path| path_text(path)),
        ccs_executable: ccs.as_ref().map(|path| path_text(path)),
        keil_path: keil_root.as_ref().map(|path| path_text(path)),
        keil_executable: keil.as_ref().map(|path| path_text(path)),
        sysconfig_path: sysconfig.as_ref().map(|path| path_text(path)),
        // 转换只用 CLI，而 CCS 20/21 自带的 SysConfig 根本没有 GUI 脚本，
        // 这里报 GUI 路径的话，界面会显示一个并不存在的文件。
        sysconfig_executable: sysconfig
            .as_ref()
            .map(|path| path_text(&sysconfig_cli_executable(path))),
        ccs_installations,
        warnings,
    })
}

pub fn discover_keil_environment(
    request: &KeilEnvironmentRequest,
) -> Result<KeilEnvironmentDiscovery, String> {
    check_search_depth(request.search_depth)?;
    let sdk = discover_sdk(&request.sdk_path);
    let sdk_version = sdk.as_ref().and_then(|path| validate_sdk(path).ok());
    let keil = discover_keil(&request.keil_path, request.search_depth);
    // Keil 环境这条路径上没有 CCS 输入框，但 SysConfig 最常见的位置恰恰是 CCS 安装目录
    // 里那一份。这里顺手按默认位置找一次 CCS，找不到也不影响后面的 C:\ti 兜底。
    let ccs_installations = list_ccs_installations();
    let ccs = discover_ccs("", request.search_depth, &ccs_installations);
    let sysconfig = discover_sysconfig(
        &request.sysconfig_path,
        ccs.as_deref(),
        SysConfigNeed::KeilTools,
    );
    let mut warnings = Vec::new();
    if sdk.is_none() {
        warnings.push("未找到 MSPM0 SDK；一键配置前需要手动选择".into());
    }
    if keil.is_none() {
        warnings.push("未找到 Keil；一键配置前需要手动选择".into());
    }
    if sysconfig.is_none() {
        warnings.push(
            "未找到带图形界面的 SysConfig（需包含 sysconfig_gui.bat）；一键配置前需要手动选择或独立安装"
                .into(),
        );
    } else if request.sysconfig_path.trim().is_empty() && ccs_installations.len() > 1 {
        // 这条路径上没有 CCS 输入框、也就没法用下拉切换，而 SysConfig 是顺着自动找到
        // 的那套 CCS 挑出来的。装了多套时说清它来自哪里——要换直接改 SysConfig 路径。
        if let Some(path) = sysconfig.as_ref() {
            warnings.push(format!(
                "检测到多套 CCS，当前 SysConfig 取自 {}；如需使用其他版本，请直接指定 SysConfig 根目录。",
                path_text(path)
            ));
        }
    }
    let keil_root = keil
        .as_ref()
        .and_then(|path| path.parent().and_then(Path::parent).map(Path::to_path_buf));
    Ok(KeilEnvironmentDiscovery {
        sdk_path: sdk.as_ref().map(|path| path_text(path)),
        sdk_version,
        keil_path: keil_root.as_ref().map(|path| path_text(path)),
        keil_executable: keil.as_ref().map(|path| path_text(path)),
        sysconfig_path: sysconfig.as_ref().map(|path| path_text(path)),
        sysconfig_executable: sysconfig
            .as_ref()
            .map(|path| path_text(&sysconfig_gui_executable(path))),
        warnings,
    })
}

/// TI 的安装器默认把东西放在 `<盘符>:\ti` 下。原先只看 C 和 D 两个盘写死，
/// 装在 E/F 盘的用户怎么调「搜索层级」下拉框都是红色的「未找到」——那个下拉框
/// 根本不作用于这里。改成遍历所有存在的固定盘。
fn tool_install_roots(folder: &str) -> Vec<PathBuf> {
    ('A'..='Z')
        .map(|drive| PathBuf::from(format!("{drive}:\\")).join(folder))
        .filter(|path| path.is_dir())
        .collect()
}

fn discover_sdk(selected: &str) -> Option<PathBuf> {
    if !selected.is_empty() {
        let path = PathBuf::from(selected);
        if validate_sdk(&path).is_ok() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    for root in tool_install_roots("ti") {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if let Ok(version) = validate_sdk(&path) {
                candidates.push((version_key(&version), path));
            }
        }
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    candidates.pop().map(|value| value.1)
}

/// 默认安装根下的搜索深度，**故意**不跟随用户选的「搜索层级」。
///
/// 那个下拉框描述的是「在你指定的目录下往下找几层」，默认 2。而默认根 `<盘符>:\ti`
/// 到 eclipsec.exe 有四层（`ti\ccs2100\ccs\eclipse\eclipsec.exe`），跟随用户设置的话，
/// 绝大多数人用默认值就再也检测不到 CCS——这是已知布局，深度应该由布局决定。
const DEFAULT_ROOT_SEARCH_DEPTH: u8 = 4;

/// 找出该用哪套 CCS。
///
/// `installations` 是 [`list_ccs_installations`] 已经扫出来的结果——默认根的兜底
/// 直接从里面挑，不再自己重扫一遍。这两者本来扫的就是同一批目录、同一个深度、
/// 同一个判据，各扫一次等于把 `X:\ti`（底下还挂着几千个目录的 SDK）走两遍，
/// 而这是每次点「自动检测」都要付的固定成本。
fn discover_ccs(selected: &str, depth: u8, installations: &[CcsInstallation]) -> Option<PathBuf> {
    if !selected.is_empty() {
        if let Ok(path) = locate_ccs_server(Path::new(selected), depth) {
            return Some(path);
        }
    }
    // 先找到先用，不按版本挑：CCS 12 建的工程通常还得用 CCS 12 打开。
    installations
        .iter()
        .find_map(|item| locate_ccs_server(Path::new(&item.path), DEFAULT_ROOT_SEARCH_DEPTH).ok())
}

/// 列出默认根下所有能识别出的 CCS 安装（按目录名排序，去重）。
///
/// 自动检测本身仍然是「先找到先用」、不按版本挑：「最新」未必是用户想要的，
/// CCS 12 建的工程通常还得用 CCS 12 打开。既然这里已经把它们都找出来了，就一并
/// 回传给界面做下拉切换，让用户自己选。
fn list_ccs_installations() -> Vec<CcsInstallation> {
    let mut found = Vec::new();
    for root in tool_install_roots("ti") {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            // 每个安装根下最多认一个入口，避免同一套 CCS 因为 eclipse\ 和 theia\
            // 各有一个可执行文件而被数成两套。
            if locate_ccs_server(&path, DEFAULT_ROOT_SEARCH_DEPTH).is_ok() {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
        .into_iter()
        .map(|path| CcsInstallation {
            name: path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("CCS")
                .to_string(),
            path: path_text(&path),
        })
        .collect()
}

fn discover_keil(selected: &str, depth: u8) -> Option<PathBuf> {
    if !selected.is_empty() {
        if let Ok(path) = locate_uv4(Path::new(selected), depth) {
            return Some(path);
        }
    }
    let registry_path =
        query_registry_string(r"HKLM\SOFTWARE\WOW6432Node\Keil\Products\MDK", "Path")
            .or_else(|| query_registry_string(r"HKLM\SOFTWARE\Keil\Products\MDK", "Path"));
    registry_path
        .as_deref()
        .and_then(|path| Path::new(path).parent())
        .and_then(|path| locate_uv4(path, depth).ok())
        .or_else(|| {
            // 同 discover_sdk：不再只认 C/D 两个盘。这里的 depth 沿用用户设置——
            // Keil_v5 到 UV4.exe 只有一层（`Keil_v5\UV4\UV4.exe`），默认 2 级够用。
            tool_install_roots("Keil_v5")
                .into_iter()
                .find_map(|path| locate_uv4(&path, depth.max(2)).ok())
        })
}

fn discover_pack(
    selected: &str,
    keil_executable: Option<&Path>,
    device: &str,
) -> Option<PackCandidate> {
    let selected = if !selected.is_empty() {
        let path = PathBuf::from(selected);
        if let Ok((name, version, devices)) = validate_pack(&path) {
            if devices.iter().any(|value| value == device) {
                Some(PackCandidate {
                    installed: is_installed_pack_path(&path),
                    path,
                    name,
                    version,
                })
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    if selected.as_ref().is_some_and(|value| value.installed) {
        return selected;
    }
    let pack_roots = keil_executable
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(|path| {
            [
                path.join("ARM").join("PACK"),
                path.join("ARM").join("Packs"),
            ]
        })
        .unwrap_or_default();
    pack_roots
        .iter()
        .find_map(|root| find_pack_candidate(&root.join("TexasInstruments"), device, true, 4))
        .or(selected)
        .or_else(|| {
            pack_roots
                .iter()
                .find_map(|root| find_pack_candidate(&root.join(".Web"), device, false, 1))
        })
}

fn find_pack_candidate(
    root: &Path,
    device: &str,
    installed: bool,
    depth: usize,
) -> Option<PackCandidate> {
    fn visit(
        root: &Path,
        device: &str,
        installed: bool,
        depth: usize,
        candidates: &mut Vec<PackCandidate>,
    ) {
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() && depth > 0 {
                visit(&path, device, installed, depth - 1, candidates);
                continue;
            }
            if path
                .extension()
                .and_then(|value| value.to_str())
                .is_none_or(|value| !value.eq_ignore_ascii_case("pdsc"))
            {
                continue;
            }
            let Ok((name, version, devices)) = validate_pack(&path) else {
                continue;
            };
            if devices.iter().any(|value| value == device) {
                candidates.push(PackCandidate {
                    path: if installed {
                        path.parent().unwrap_or(root).to_path_buf()
                    } else {
                        path
                    },
                    name,
                    version,
                    installed,
                });
            }
        }
    }

    let mut candidates = Vec::new();
    visit(root, device, installed, depth, &mut candidates);
    candidates.sort_by_key(|value| version_key(&value.version));
    candidates.pop()
}

fn is_installed_pack_path(path: &Path) -> bool {
    let text = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    (text.contains(r"\arm\pack\") || text.contains(r"\arm\packs\"))
        && !text.contains(r"\pack\.")
        && !text.contains(r"\packs\.")
}

fn pack_download_url(name: &str) -> String {
    format!(
        "https://www.keil.arm.com/packs/{}-texasinstruments/boards/",
        name.to_ascii_lowercase()
    )
}

fn discover_sysconfig(
    selected: &str,
    ccs_executable: Option<&Path>,
    need: SysConfigNeed,
) -> Option<PathBuf> {
    if !selected.is_empty() {
        if let Some(path) = normalize_sysconfig_path(Path::new(selected), need) {
            return Some(path);
        }
    }
    // 先只在当前这套 CCS 的安装目录里找。两代 CCS 各自带一份 SysConfig
    // （12.8.1 是 `ccs\utils\sysconfig_1.21.0`，21.0.0 是 `ccs\utils\sysconfig_1.28.0`
    // 外加安装根下的 `sysconfig_1.26.2`），装了两代的机器上，把所有候选混在一起再按
    // 版本号取最大，会给 CCS 12 的工程配上 CCS 21 的 SysConfig——而 README 明确说过
    // 版本必须和原工程一致，否则生成文件和外设配置都可能对不上。
    //
    // 只有本套 CCS 里一个都没有时，才退回到全盘扫描。
    if let Some(ccs) = ccs_executable {
        if let Some(root) = ccs.parent().and_then(Path::parent).and_then(Path::parent) {
            let mut bundled = Vec::new();
            collect_sysconfig_paths(root, 2, need, &mut bundled);
            if let Some(best) = pick_newest_sysconfig(bundled) {
                return Some(best);
            }
        }
    }
    let mut candidates = Vec::new();
    for root in tool_install_roots("ti") {
        collect_sysconfig_paths(&root, 2, need, &mut candidates);
    }
    pick_newest_sysconfig(candidates)
}

/// 同一套 CCS 里可能装了不止一个版本，这时取版本号最大的那个。
fn pick_newest_sysconfig(mut candidates: Vec<PathBuf>) -> Option<PathBuf> {
    candidates.sort_by_key(|path| {
        version_key(
            path.file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default(),
        )
    });
    candidates.pop()
}

/// SysConfig 目录要满足到什么程度才算可用。
///
/// 两个功能对它的要求本来就不同，混成一套判据会误伤：CCS 20/21 自带的 SysConfig
/// （`<CCS 安装根>\sysconfig_x.y.z`）**只有 `sysconfig_cli.bat`，没有
/// `sysconfig_gui.bat`**——GUI 已经并进 Theia，不再单独提供启动脚本。要求两个都在的话，
/// 装了 CCS 21 的用户会被告知「未找到 SysConfig」，转出来的 Keil 工程也拿不到
/// 构建前自动重新生成配置的那一步，而那份 CLI 明明完全够用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SysConfigNeed {
    /// 工程转换：只需要 CLI，用来在 Keil 构建前重新生成 ti_msp_dl_config.*。
    Convert,
    /// 一键配置 Keil Tools 菜单：要往菜单里写 GUI 的启动命令，必须有 GUI。
    KeilTools,
}

fn normalize_sysconfig_path(path: &Path, need: SysConfigNeed) -> Option<PathBuf> {
    let root = if path.is_file()
        && path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| {
                value.eq_ignore_ascii_case("sysconfig_gui.bat")
                    || value.eq_ignore_ascii_case("sysconfig_cli.bat")
            }) {
        path.parent()?
    } else {
        path
    };
    // CLI 是两种用途的共同底线：没有它连转换都做不了。
    if !root.join("sysconfig_cli.bat").is_file() {
        return None;
    }
    match need {
        SysConfigNeed::Convert => Some(root.to_path_buf()),
        SysConfigNeed::KeilTools => sysconfig_gui_executable(root)
            .is_file()
            .then(|| root.to_path_buf()),
    }
}

fn collect_sysconfig_paths(
    root: &Path,
    depth: usize,
    need: SysConfigNeed,
    candidates: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        // 这里原先用的是 path.is_dir()——行为恰好是对的（会跟进 junction），
        // 但和其余遍历器的写法不一致。统一走 should_descend，语义不变。
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !should_descend(&entry, &file_type, LinkPolicy::Follow) {
            continue;
        }
        let path = entry.path();
        if path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.starts_with("sysconfig_"))
            && normalize_sysconfig_path(&path, need).is_some()
        {
            candidates.push(path);
        } else if depth > 0 {
            collect_sysconfig_paths(&path, depth - 1, need, candidates);
        }
    }
}

fn sysconfig_gui_executable(root: &Path) -> PathBuf {
    root.join("sysconfig_gui.bat")
}

pub fn configure_keil_sysconfig(
    request: &KeilSysConfigRequest,
) -> Result<KeilSysConfigResult, String> {
    check_search_depth(request.search_depth)?;
    let sdk = Path::new(&request.sdk_path);
    let sdk_version = validate_sdk(sdk)?;
    locate_uv4(Path::new(&request.keil_path), request.search_depth)?;
    let sysconfig =
        normalize_sysconfig_path(Path::new(&request.sysconfig_path), SysConfigNeed::KeilTools)
            .ok_or("SysConfig 路径无效：未找到 sysconfig_gui.bat 或 sysconfig_cli.bat")?;
    let executable = sysconfig_gui_executable(&sysconfig);
    let command = format!("\"{}\"", executable.display());
    let working_directory = path_text(sdk);
    let arguments = "--compiler keil -s \".metadata\\product.json\" \"#E\"".to_string();
    let title = format!("TI工具箱 SysConfig - SDK {sdk_version}");
    let key = keil_tool_registry_key()
        .ok_or("未找到 Keil 用户配置；请先启动一次 Keil µVision，再重新执行一键配置")?;
    let registry = query_registry_key(&key)?;
    let (slot, equivalent) =
        choose_keil_tool_slot(&registry, &command, &working_directory, &arguments)
            .ok_or("Keil Tools 菜单没有可用配置槽位")?;
    let (updated_files, backup_files) =
        update_sdk_keil_sysconfig_files(sdk, &sdk_version, &sysconfig)?;
    if equivalent {
        return Ok(KeilSysConfigResult {
            changed: !updated_files.is_empty(),
            slot,
            title: "已存在等效 SysConfig 工具".into(),
            executable: path_text(&executable),
            working_directory,
            arguments,
            updated_files,
            backup_files,
        });
    }

    write_keil_tool_slot(&key, slot, &working_directory, &command, &arguments, &title)?;
    Ok(KeilSysConfigResult {
        changed: true,
        slot,
        title,
        executable: path_text(&executable),
        working_directory,
        arguments,
        updated_files,
        backup_files,
    })
}

fn update_sdk_keil_sysconfig_files(
    sdk: &Path,
    sdk_version: &str,
    sysconfig: &Path,
) -> Result<(Vec<String>, Vec<String>), String> {
    let keil = sdk.join("tools").join("keil");
    let bat_path = keil.join("syscfg.bat");
    let cfg_path = keil.join("MSPM0_SDK_syscfg_menu_import.cfg");
    let bat = fs::read_to_string(&bat_path)
        .map_err(|error| format!("无法读取 {}：{error}", bat_path.display()))?;
    let cfg = fs::read_to_string(&cfg_path)
        .map_err(|error| format!("无法读取 {}：{error}", cfg_path.display()))?;
    let (updated_bat, updated_cfg) =
        render_keil_sysconfig_files(&bat, &cfg, sdk, sdk_version, sysconfig)?;
    let mut updated_files = Vec::new();
    let mut backup_files = Vec::new();
    for (path, current, updated) in [
        (&bat_path, bat.as_str(), updated_bat.as_str()),
        (&cfg_path, cfg.as_str(), updated_cfg.as_str()),
    ] {
        if current == updated {
            continue;
        }
        let file_name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("config");
        let backup = path.with_file_name(format!("{file_name}.ti-toolbox.bak"));
        if !backup.exists() {
            fs::copy(path, &backup)
                .map_err(|error| format!("无法备份 {}：{error}", path.display()))?;
            backup_files.push(path_text(&backup));
        }
        fs::write(path, updated)
            .map_err(|error| format!("无法更新 {}：{error}", path.display()))?;
        updated_files.push(path_text(path));
    }
    Ok((updated_files, backup_files))
}

fn render_keil_sysconfig_files(
    bat: &str,
    cfg: &str,
    sdk: &Path,
    sdk_version: &str,
    sysconfig: &Path,
) -> Result<(String, String), String> {
    let sysconfig_version = sysconfig
        .file_name()
        .and_then(|value| value.to_str())
        .and_then(|value| value.strip_prefix("sysconfig_"))
        .unwrap_or("custom");
    let bat = replace_config_line(
        bat,
        "set SYSCFG_PATH=",
        &format!(
            "set SYSCFG_PATH=\"{}\"",
            sysconfig.join("sysconfig_cli.bat").display()
        ),
    )?;
    let cfg = replace_config_line(
        cfg,
        "[",
        &format!(
            "[Sysconfig v{sysconfig_version} - MSPM0 SDK v{}]",
            sdk_version.replace('.', "_")
        ),
    )?;
    let cfg = replace_config_line(
        &cfg,
        "Command=",
        &format!(
            "Command=\"{}\"",
            sysconfig_gui_executable(sysconfig).display()
        ),
    )?;
    let cfg = replace_config_line(
        &cfg,
        "Initial Folder=",
        &format!("Initial Folder={}", sdk.display()),
    )?;
    Ok((bat, cfg))
}

fn replace_config_line(content: &str, prefix: &str, replacement: &str) -> Result<String, String> {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut found = false;
    let mut lines = content
        .lines()
        .map(|line| {
            if !found && line.trim_start().starts_with(prefix) {
                found = true;
                replacement
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join(newline);
    if !found {
        return Err(format!("配置文件缺少 {prefix} 配置项"));
    }
    if content.ends_with('\n') {
        lines.push_str(newline);
    }
    Ok(lines)
}

/// Keil 安装时用本机代码页写入这个键名，中文系统上「µVision5」会被写成乱码的
/// 「礦ision5」，两种拼法在真实机器上都出现过，所以三个候选都要试。
fn keil_tool_registry_key() -> Option<String> {
    ["礦ision5", "µVision5", "UVision5"]
        .into_iter()
        .map(|name| format!(r"HKCU\Software\Keil\{name}"))
        .find(|parent| {
            reg_command()
                .args(["query", parent])
                .output()
                .is_ok_and(|output| output.status.success())
        })
        .map(|parent| format!(r"{parent}\ToolM"))
}

fn choose_keil_tool_slot(
    registry: &str,
    command: &str,
    working_directory: &str,
    arguments: &str,
) -> Option<(u8, bool)> {
    #[derive(Default)]
    struct Tool<'a> {
        title: &'a str,
        command: &'a str,
        directory: &'a str,
        arguments: &'a str,
    }

    // reg query 不保证同一槽位的各项连续出现。即使只剩 Mfg 也要视为已占用。
    let mut slots = BTreeMap::<u8, Tool>::new();
    for line in registry.lines() {
        let Some(name) = line.split_whitespace().next() else {
            continue;
        };
        let Some((field, slot)) = tool_value_slot(name) else {
            continue;
        };
        let tool = slots.entry(slot).or_default();
        let Some((_, value)) = line.split_once("REG_SZ") else {
            continue;
        };
        match field {
            "Mtx" => tool.title = value.trim(),
            "Mex" => tool.command = value.trim(),
            "Mid" => tool.directory = value.trim(),
            "Mag" => tool.arguments = value.trim(),
            _ => {}
        }
    }

    // 参数中的 .metadata\product.json 相对于工作目录解析，切换 SDK 时必须更新 Mid。
    let equivalent = |tool: &Tool| {
        tool.command.eq_ignore_ascii_case(command)
            && tool.directory.eq_ignore_ascii_case(working_directory)
            && tool.arguments == arguments
    };
    if let Some((&slot, tool)) = slots.iter().find(|(_, tool)| {
        tool.title == "TI工具箱 SysConfig" || tool.title.starts_with("TI工具箱 SysConfig - SDK ")
    }) {
        return Some((slot, equivalent(tool)));
    }
    if let Some((&slot, _)) = slots.iter().find(|(_, tool)| equivalent(tool)) {
        return Some((slot, true));
    }
    (0..=u8::MAX)
        .find(|slot| !slots.contains_key(slot))
        .map(|slot| (slot, false))
}

fn tool_value_slot(name: &str) -> Option<(&'static str, u8)> {
    let prefix = name.get(..3)?;
    let field = ["Mfg", "Mtx", "Mid", "Mex", "Mag"]
        .into_iter()
        .find(|field| field.eq_ignore_ascii_case(prefix))?;
    Some((field, name[3..].parse().ok()?))
}

/// Keil Tools 菜单的一个槽位由 5 个值共同描述：写到一半失败会在菜单里留下一个
/// 「有标题、没命令」的坏条目，用户点下去只会报错，而且下次运行时这个槽位已被占用。
///
/// 所以逐个记录写成功的值，任何一步失败就把整个槽位删干净——回到「没配过」的状态，
/// 用户重跑一次一键配置即可。复用自己上次的槽位时这会连旧配置一起删掉，
/// 但半截的菜单项比缺一项更糟，宁可让用户重来一次。
fn write_keil_tool_slot(
    key: &str,
    slot: u8,
    working_directory: &str,
    command: &str,
    arguments: &str,
    title: &str,
) -> Result<(), String> {
    write_keil_tool_slot_with(
        |name, kind, value| add_registry_value(key, name, kind, value),
        |name| delete_registry_value(key, name),
        slot,
        working_directory,
        command,
        arguments,
        title,
    )
}

/// [`write_keil_tool_slot`] 的可测形态：把两个注册表操作作为参数注入。
///
/// 这是全仓唯一会改用户机器持久状态的写路径，而它的回滚语义（写一半失败要把整个
/// 槽位删干净）恰恰最需要测试。直接 `reg_command()` 没有可替换的缝，测试就只能
/// 去真的动用户注册表——所以把缝留在这里。
fn write_keil_tool_slot_with(
    mut add: impl FnMut(&str, &str, &str) -> Result<(), String>,
    mut remove: impl FnMut(&str) -> Result<(), String>,
    slot: u8,
    working_directory: &str,
    command: &str,
    arguments: &str,
    title: &str,
) -> Result<(), String> {
    let values = [
        (format!("Mfg{slot}"), "REG_DWORD", "2304"),
        (format!("Mid{slot}"), "REG_SZ", working_directory),
        (format!("Mex{slot}"), "REG_SZ", command),
        (format!("Mag{slot}"), "REG_SZ", arguments),
        (format!("Mtx{slot}"), "REG_SZ", title),
    ];
    for (name, kind, value) in &values {
        let Err(error) = add(name, kind, value) else {
            continue;
        };
        // 回滚要删的是这个槽位的**全部** 5 个值，不是本次刚写进去的那几个：
        // choose_keil_tool_slot 可能返回一个上次已经配过的槽位（own_slot），那里本来
        // 就有整套旧值，只删本次写的会留下 Mag/Mtx——Keil Tools 菜单里就多出一条
        // 「有标题、没命令」的坏项，而且下次还会被按 Mtx 前缀重新认领。
        //
        // 另外必须用 fold 而不是 all：all 遇到第一个 false 就短路，剩下的值再没人删。
        // 值本来就不存在导致的删除失败要当成成功，否则一次干净的回滚会被报成失败。
        let rolled_back = values.iter().fold(true, |ok, (name, _, _)| {
            let removed = remove(name).is_ok();
            ok && removed
        });
        return Err(if rolled_back {
            error
        } else {
            format!(
                "{error}；且未能清理已写入的部分，请在 Keil 的 Tools 菜单中手动删除第 {slot} 项"
            )
        });
    }
    Ok(())
}

/// 用户点了取消之后传给前端的错误文案。前端靠它把「取消」和真正的失败区分开，
/// 所以两边必须是同一个字符串——改这里就要同步改 `src/main.ts`。
///
/// crate 内部**不要**再直接用这个常量比较，用 [`BuildError::Cancelled`]：
/// 字符串相等是个太容易被破坏的约定，谁在中间多套一层
/// `.map_err(|e| format!("...：{e}"))`，取消就会被渲染成红色的构建失败，
/// 而 cargo test 全绿——这类错误只有真的按一次取消按钮才发现得了。
pub const BUILD_CANCELLED: &str = "构建已被用户取消";

/// 构建链路内部用的错误类型。
///
/// 把「用户主动取消」和「真的失败了」分成两个变体，[`BuildError::prefixed`] 在类型上
/// 就只对 `Failed` 生效——取消**加不上**前缀，不需要每个调用点都记得特判。
/// 对外仍然映射回 `String`，IPC 契约和 `tests/public_api.rs` 都不受影响。
#[derive(Debug, Clone, PartialEq, Eq)]
enum BuildError {
    Cancelled,
    Failed(String),
}

impl BuildError {
    /// 给错误加上「哪一步失败了」的前缀。取消是用户的主动选择、不是某一步挂了，
    /// 所以这里对它是空操作——这正是从字符串升成类型换来的性质。
    fn prefixed(self, prefix: &str) -> Self {
        match self {
            Self::Cancelled => Self::Cancelled,
            Self::Failed(message) => Self::Failed(format!("{prefix}：{message}")),
        }
    }

    /// 出 crate 时映射回前端约定的字符串。
    fn into_message(self) -> String {
        match self {
            Self::Cancelled => BUILD_CANCELLED.to_string(),
            Self::Failed(message) => message,
        }
    }
}

impl From<String> for BuildError {
    fn from(message: String) -> Self {
        // 从下层 `Result<_, String>` 接上来时，仍然认一次那个约定字符串：
        // 底层还有若干函数（如 locate_tool、inspect_project）返回纯 String。
        if message == BUILD_CANCELLED {
            Self::Cancelled
        } else {
            Self::Failed(message)
        }
    }
}

impl From<&str> for BuildError {
    fn from(message: &str) -> Self {
        Self::from(message.to_string())
    }
}

/// 构建过程要往外传的两件事：日志，以及「用户是不是点了取消」。
///
/// 打包成一个上下文而不是给每层各加一个参数，是因为校验链路有六七层深
/// （validate_* → run_ccs → run_streaming_command），逐层加参数很容易漏掉某一层，
/// 而漏掉的那一层恰恰就是取消按钮按下去没反应的地方。
pub struct BuildContext<'a> {
    progress: &'a mut dyn FnMut(&str),
    cancelled: &'a dyn Fn() -> bool,
}

impl BuildContext<'_> {
    fn emit(&mut self, chunk: &str) {
        (self.progress)(chunk);
    }

    fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    /// 在每个会拉起子进程的步骤之前调一次：已经取消了就不该再启动下一个进程。
    fn bail_if_cancelled(&self) -> Result<(), String> {
        if self.cancelled() {
            return Err(BUILD_CANCELLED.into());
        }
        Ok(())
    }
}

// 该公共边界原样接收构建参数和进度/取消回调，封装成一次性参数对象只会增加调用复杂度。
#[allow(clippy::too_many_arguments)]
pub fn validate_project_build_with_progress<F, C>(
    project_path: &Path,
    project_kind: Option<ProjectKind>,
    ccs_path: &Path,
    keil_path: &Path,
    ccs_in_place: bool,
    search_depth: u8,
    mut progress: F,
    cancelled: C,
) -> Result<BuildValidationReport, String>
where
    F: FnMut(&str),
    C: Fn() -> bool,
{
    check_search_depth(search_depth)?;
    let mut context = BuildContext {
        progress: &mut progress,
        cancelled: &cancelled,
    };
    match project_kind.map_or_else(|| detect_project(project_path), Ok)? {
        ProjectKind::Ccs => validate_ccs_build(
            ccs_path,
            project_path,
            ccs_in_place,
            search_depth,
            &mut context,
        ),
        ProjectKind::Keil => {
            validate_keil_build(keil_path, project_path, search_depth, &mut context)
        }
    }
}

pub fn cleanup_validation_copy(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let temp = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let path = path.canonicalize().map_err(|error| error.to_string())?;
    if path.parent() != Some(temp.as_path()) || !is_validation_dir(&path) {
        return Err("拒绝清理非 TI工具箱 临时验证目录".into());
    }
    fs::remove_dir_all(path).map_err(|error| format!("无法清理临时验证目录：{error}"))
}

fn validate_ccs_build(
    ccs_path: &Path,
    project_path: &Path,
    ccs_in_place: bool,
    search_depth: u8,
    context: &mut BuildContext<'_>,
) -> Result<BuildValidationReport, String> {
    let server = locate_ccs_server(ccs_path, search_depth)?;
    let ccs_root = server
        .parent()
        .and_then(Path::parent)
        .ok_or("无法确定 CCS 安装根目录")?;
    let gmake = ccs_root.join("utils/bin/gmake.exe");
    if !gmake.is_file() {
        return Err(format!("CCS 缺少构建工具：{}", gmake.display()));
    }

    let inspection = inspect_ccs(project_path)?;
    let project_root = if project_path.is_dir() {
        project_path
    } else {
        project_path.parent().ok_or("无法确定 CCS 工程目录")?
    };
    let projectspec = (!project_root.join(".cproject").is_file())
        .then(|| find_ccs_projectspec(project_root))
        .transpose()?
        .flatten();
    let import_location = projectspec.as_deref().unwrap_or(project_root);
    sweep_stale_validation_dirs();
    let mut temp = ScopedDir::create(validation_dir())?;
    let temp_path = temp.path().to_path_buf();
    let metadata = temp_path.join(CCS_METADATA);
    let workspace = temp_path.join(CCS_WORKSPACE);
    fs::create_dir_all(&metadata)
        .map_err(|error| format!("无法创建 CCS 元数据目录 {}：{error}", metadata.display()))?;
    fs::create_dir_all(&workspace)
        .map_err(|error| format!("无法创建 CCS 工作区目录 {}：{error}", workspace.display()))?;

    let uses_temp_project = !ccs_in_place || projectspec.is_some();
    let result = (|| {
        let import_path = import_location.to_string_lossy();
        let mut import_arguments = vec!["-ccs.location", import_path.as_ref()];
        if uses_temp_project {
            import_arguments.push("-ccs.copyIntoWorkspace");
        }
        context.emit("===== 导入 CCS 工程 =====\n");
        let import = run_ccs(
            &server,
            &metadata,
            &workspace,
            "importProject",
            &import_arguments,
            context,
        )?;
        if !import.status.success() {
            return Err(format!("CCS 导入工程失败：\n{}", import.log));
        }

        context.bail_if_cancelled()?;
        context.emit("\n===== CCS Clean Build =====\n");
        let clean = run_ccs(
            &server,
            &metadata,
            &workspace,
            "buildProject",
            &[
                "-ccs.projects",
                &inspection.name,
                "-ccs.buildType",
                "clean",
                "-ccs.listProblems",
            ],
            context,
        )?;
        context.bail_if_cancelled()?;
        context.emit("\n===== CCS Full Build =====\n");
        let full = run_ccs(
            &server,
            &metadata,
            &workspace,
            "buildProject",
            &[
                "-ccs.projects",
                &inspection.name,
                "-ccs.buildType",
                "full",
                "-ccs.listProblems",
            ],
            context,
        )?;
        let mut log = format!("{}\n{}", clean.log, full.log);
        let normal_success =
            ccs_normal_build_succeeded(clean.status.success(), full.status.success(), &full.log);
        if !normal_success {
            return Ok(BuildValidationReport {
                success: false,
                summary: "CCS Clean + Full Build 失败".into(),
                log,
                log_path: None,
                validated_project_path: None,
                cleanup_path: None,
            });
        }

        let built_project = if uses_temp_project {
            find_imported_ccs_project(&workspace, &metadata, &inspection.name)?
        } else {
            project_root.to_path_buf()
        };
        let build_dir = find_ccs_build_dir(&built_project, 4)
            .ok_or("CCS 构建成功，但未找到生成的 makefile/ccsObjs.opt")?;
        context.bail_if_cancelled()?;
        context.emit("\n===== CCS 严格编译验证（链接时保留未使用 section）=====\n");
        let strict = run_strict_ccs_link(&gmake, &build_dir, &temp_path, context)?;
        let CommandResult {
            status,
            log: strict_log,
        } = strict;
        log.push_str("\n\n===== CCS 严格编译验证（链接时保留未使用 section）=====\n");
        log.push_str(&strict_log);
        let success = status.success();
        Ok(BuildValidationReport {
            success,
            summary: if success {
                "CCS Clean + Full Build 与严格编译验证均通过".into()
            } else if strict_log.contains("unresolved symbols remain") {
                "CCS 普通编译通过；严格编译 Error：保留未使用 section 后发现未定义符号".into()
            } else {
                "CCS 普通编译通过；Error 来自严格编译验证（普通编译可能不报错）".into()
            },
            log,
            log_path: None,
            validated_project_path: (success && uses_temp_project)
                .then(|| built_project.to_string_lossy().into_owned()),
            cleanup_path: (success && uses_temp_project)
                .then(|| temp_path.to_string_lossy().into_owned()),
        })
    })();
    // 只有「校验通过且工程是拷进临时目录的」这一种情况需要把目录留着——前端还要拿它去
    // 打开构建产物，之后再调 cleanup_validation_copy 收尾。其余所有路径（含中途 `?` 早退）
    // 都由 ScopedDir 的 Drop 负责删掉。
    if result
        .as_ref()
        .is_ok_and(|report| report.success && uses_temp_project)
    {
        temp.keep();
    }
    result
}

/// Clean + Full Build 两步跑完之后的成败判定。
///
/// 汇总行**只能**在 full build 自己的日志里找。clean 步骤也会打印一行
/// `0 out of N projects have errors`，所以把 `clean.log` 和 `full.log` 拼起来再交给
/// [`ccs_reported_no_errors`] 扫描，clean 的那一行会永远命中、full 里真正的错误汇总
/// 被整个盖掉，这条检查就完全失效——而加它的前提正是「eclipsec 构建失败时仍可能返回 0」。
/// clean 步骤本身只看退出码：它是否打印汇总行没有验证过，强行要求会把正常构建判成失败。
fn ccs_normal_build_succeeded(clean_ok: bool, full_ok: bool, full_log: &str) -> bool {
    clean_ok && full_ok && ccs_reported_no_errors(full_log)
}

/// CCS 在构建收尾时会打印 `N out of M projects have errors`。
/// 这里原先硬匹配整句 `0 out of 1 projects have errors`：工程一旦带上被引用的子工程，
/// M 就不再是 1，一次干净的构建反而会被判成失败。只认前面那个计数，总数不作要求。
fn ccs_reported_no_errors(log: &str) -> bool {
    log.lines().any(|line| {
        let Some((head, tail)) = line.split_once(" out of ") else {
            return false;
        };
        // `10 out of ...` 里的 0 不算，所以要取「空白分隔的最后一段」而不是看结尾字符。
        head.split_whitespace().next_back() == Some("0")
            && tail.split_once(' ').is_some_and(|(total, rest)| {
                !total.is_empty()
                    && total.bytes().all(|byte| byte.is_ascii_digit())
                    && rest.trim_end().starts_with("projects have errors")
            })
    })
}

fn run_ccs(
    server: &Path,
    metadata: &Path,
    workspace: &Path,
    application: &str,
    arguments: &[&str],
    context: &mut BuildContext<'_>,
) -> Result<CommandResult, String> {
    let application = ccs_application(server, application);
    let mut command = console_command(server);
    command
        .args(["-nosplash", "-data"])
        .arg(metadata)
        .args(["-application", &application, "-ccs.launcher", "ti-toolbox"])
        .arg("-ccs.defaultImportDestination")
        .arg(workspace)
        .args(arguments);
    run_streaming_command(&mut command, context).map_err(|error| {
        BuildError::from(error)
            .prefixed("CCS 调用失败")
            .into_message()
    })
}

fn ccs_application(server: &Path, application: &str) -> String {
    let namespace = if server
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("eclipsec.exe"))
    {
        "com.ti.ccstudio.apps"
    } else {
        "com.ti.ccs.apps"
    };
    format!("{namespace}.{application}")
}

fn run_strict_ccs_link(
    gmake: &Path,
    build_dir: &Path,
    temp: &Path,
    context: &mut BuildContext<'_>,
) -> Result<CommandResult, String> {
    let makefile = fs::read_to_string(build_dir.join("makefile"))
        .map_err(|error| format!("无法读取 CCS makefile：{error}"))?;
    let (patched, target, artifacts) = strict_makefile(&makefile)?;
    let strict_makefile = temp.join("strict-validation.mk");
    fs::write(&strict_makefile, patched).map_err(|error| {
        format!(
            "无法写入严格链接 makefile {}：{error}",
            strict_makefile.display()
        )
    })?;
    let mut command = console_command(gmake);
    command
        .args(["-f"])
        .arg(&strict_makefile)
        .arg(&target)
        .args(["-r", "-O"])
        .current_dir(build_dir);
    let output = run_streaming_command(&mut command, context).map_err(|error| {
        BuildError::from(error)
            .prefixed("CCS 严格链接失败")
            .into_message()
    });
    let _ = fs::remove_file(&strict_makefile);
    for artifact in artifacts {
        let _ = fs::remove_file(build_dir.join(artifact));
    }
    output
}

fn strict_makefile(makefile: &str) -> Result<(String, String, Vec<String>), String> {
    let target = makefile
        .lines()
        .find_map(|line| {
            let (target, dependencies) = line.split_once(':')?;
            (dependencies.contains("$(OBJS)") && target.trim().ends_with(".out"))
                .then(|| target.trim().to_string())
        })
        .ok_or("CCS makefile 中未找到链接目标")?;
    if !makefile.contains("$(ORDERED_OBJS)") || !makefile.contains("-Wl,--rom_model") {
        return Err("CCS makefile 中未找到可复用的 TI 链接命令".into());
    }
    let stem = target.trim_end_matches(".out");
    let strict_stem = "ti-toolbox-strict-validation";
    let strict_target = format!("{strict_stem}.out");
    let map = format!("{strict_stem}.map");
    let xml = format!("{strict_stem}_linkInfo.xml");
    let patched = makefile
        .replace(&target, &strict_target)
        .replace(&format!("{stem}.map"), &map)
        .replace(&format!("{stem}_linkInfo.xml"), &xml)
        .replacen(
            "-Wl,--rom_model",
            "-Wl,--unused_section_elimination=off -Wl,--rom_model",
            1,
        );
    Ok((
        patched,
        strict_target.clone(),
        vec![strict_target, map, xml],
    ))
}

fn validate_keil_build(
    keil_path: &Path,
    project_path: &Path,
    search_depth: u8,
    context: &mut BuildContext<'_>,
) -> Result<BuildValidationReport, String> {
    let uv4 = locate_uv4(keil_path, search_depth)?;
    let project = if project_path.is_file() {
        project_path.to_path_buf()
    } else {
        find_project_file(project_path, "uvprojx", 3)?.ok_or("Keil 工程中未找到 .uvprojx")?
    };
    let log_path = project
        .parent()
        .unwrap_or(Path::new("."))
        .join("ti-toolbox-keil-build.log");
    // 下面靠日志内容判定成败，所以删不掉旧日志就必须停在这里：残留的上一次日志里
    // 既有 "Build Time Elapsed:" 也有 " - 0 Error(s),"，这一次哪怕根本没跑起来，
    // 轮询也会立刻读到那份旧内容并判成「构建通过」。
    if let Err(error) = fs::remove_file(&log_path) {
        if error.kind() != ErrorKind::NotFound {
            return Err(format!(
                "无法清除上一次的 Keil 构建日志 {}：{error}",
                log_path.display()
            ));
        }
    }
    context.bail_if_cancelled()?;
    context.emit("===== Keil Build =====\n");
    // UV4 只往 -o 指定的文件里写日志，没有 stdout 可流。原先用 `.status()` 阻塞等它跑完，
    // 于是（一）整个构建期间前端一行日志都看不到，跑完才一次性刷出来；
    // （二）阻塞在 wait 上，取消按钮按下去也没人理。改成 spawn + 轮询日志文件两者都解决。
    let child = console_command(&uv4)
        .arg("-b")
        .arg(&project)
        .arg("-o")
        .arg(&log_path)
        .spawn()
        .map_err(|error| format!("无法启动 Keil：{error}"))?;
    monitor_keil_build(child, &log_path, context)
}

fn monitor_keil_build(
    mut child: std::process::Child,
    log_path: &Path,
    context: &mut BuildContext<'_>,
) -> Result<BuildValidationReport, String> {
    let mut log = KeilBuildLog::default();
    let mut deadline = None;
    let mut exit_status = None;
    let mut idle_since = Instant::now();
    loop {
        if context.cancelled() {
            if exit_status.is_none() {
                kill_process_tree(&mut child);
            }
            return Err(BUILD_CANCELLED.into());
        }
        if exit_status.is_none() {
            exit_status = child
                .try_wait()
                .map_err(|error| format!("无法获取 Keil 构建进程状态：{error}"))?;
            if let Some(status) = exit_status {
                deadline = Some(Instant::now() + keil_log_grace(status.code()));
            }
        }

        // UV4 可能尚未创建日志或短暂锁定文件，下轮从同一偏移重试。
        if log.poll(log_path, context).unwrap_or(false) {
            idle_since = Instant::now();
        }
        // 结束标记可能比进程退出早。继续轮询才能响应取消和空闲超时。
        if let Some(deadline) = deadline {
            if log.finished || Instant::now() >= deadline {
                break;
            }
        } else if idle_since.elapsed() >= IDLE_TIMEOUT {
            kill_process_tree(&mut child);
            break;
        }
        thread::sleep(POLL_INTERVAL);
    }
    let hung = exit_status.is_none();
    let code = exit_status.and_then(|status| status.code());
    let log = log.finish(context);
    // UV4 -b 的退出码：0 = 没有错误也没有警告，1 = 只有警告，>= 2 一律代表出错
    // （2 错误、3 致命错误、11/12/15 打不开工程或设备库等）。
    // 日志里的 " - 0 Error(s)," 只说明「某个 target 的汇总行报了 0 个错误」，
    // 许可证不可用、工程打不开这类问题压根不会写成那种形状，所以两边都要看。
    let success = matches!(code, Some(0 | 1)) && keil_log_succeeded(&log);
    Ok(BuildValidationReport {
        success,
        summary: if success {
            "Keil 构建通过".into()
        } else {
            keil_failure_summary(hung, code, &log)
        },
        log,
        log_path: Some(log_path.to_string_lossy().into_owned()),
        validated_project_path: None,
        cleanup_path: None,
    })
}

// UV4 正常退出后允许日志延迟落盘。明确失败时常常没有结束标记，只短暂补读诊断。
fn keil_log_grace(code: Option<i32>) -> Duration {
    match code {
        Some(0 | 1) => Duration::from_secs(120),
        _ => Duration::from_secs(1),
    }
}

#[derive(Default)]
struct KeilBuildLog {
    offset: u64,
    pending: Vec<u8>,
    text: String,
    finished: bool,
}

impl KeilBuildLog {
    fn poll(&mut self, path: &Path, context: &mut BuildContext<'_>) -> std::io::Result<bool> {
        use std::io::{Seek, SeekFrom};

        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        if len < self.offset {
            // 日志被截断时，旧日志的半行和结束标记也必须丢掉。
            *self = Self::default();
        }
        if len == self.offset {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(len - self.offset).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;

        // CP936 等多字节字符可能横跨两次读取，只解码完整行。
        if let Some(last) = bytes.iter().rposition(|byte| *byte == b'\n') {
            self.pending.extend_from_slice(&bytes[..=last]);
            self.flush(context);
            self.pending.extend_from_slice(&bytes[last + 1..]);
        } else {
            self.pending.extend_from_slice(&bytes);
        }
        self.finished |= self.pending.starts_with(b"Build Time Elapsed:");
        Ok(!bytes.is_empty())
    }

    fn flush(&mut self, context: &mut BuildContext<'_>) {
        if !self.pending.is_empty() {
            let chunk = decode_console_bytes(&self.pending);
            self.finished |= chunk.contains("Build Time Elapsed:");
            context.emit(&chunk);
            self.text.push_str(&chunk);
            self.pending.clear();
        }
    }

    fn finish(mut self, context: &mut BuildContext<'_>) -> String {
        self.flush(context);
        self.text
    }
}

fn keil_log_succeeded(log: &str) -> bool {
    log.lines().any(|line| line.contains(" - 0 Error(s),"))
}

/// 工具链安静这么久就认为它挂了。UV4 的日志轮询和 `run_streaming_command` 共用
/// 同一个值——本来就是同一条策略，分成两份只会改一处漏一处。
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// 收集工程源文件时跳过的目录。
///
/// 都是构建产物或 IDE 元数据：里面的 .c/.h 是上一次编译留下的副本，收进来只会和
/// 真正的源码打架。Keil 和 CCS 两个方向必须用同一份清单——原先各写一份，靠一句
/// 「与 collect_local_sources 保持一致」的注释维持不变式，那是编译器该管的事。
const SKIPPED_DIRECTORIES: &[&str] = &[
    ".git",
    ".settings",
    "Debug",
    "Release",
    "Objects",
    "Listings",
    "targetConfigs",
];

/// 构建失败时把「为什么失败」写进 summary。原先一律是「Keil 构建失败」，
/// 而 UV4 的早退型失败根本不会在日志里留下汇总行，用户对着一份只有一行 `*** error`
/// 的日志和一句「失败」无从下手。
fn keil_failure_summary(hung: bool, code: Option<i32>, log: &str) -> String {
    if hung {
        return format!(
            "Keil 构建无响应：UV4 超过 {} 分钟没有输出，已终止",
            IDLE_TIMEOUT.as_secs() / 60
        );
    }
    match code {
        // UV4 -b 的退出码：0 = 无错误无警告，1 = 只有警告，>= 2 一律代表出错。
        // 11/12/15 这一档在日志里通常只有一行 `*** error`，连 target 汇总行都没有。
        Some(code @ 2..=3) => format!("Keil 构建失败：编译或链接报错（UV4 退出码 {code}）"),
        Some(code @ (11 | 12 | 15)) => format!(
            "Keil 无法打开工程或缺少设备支持包（UV4 退出码 {code}）：请确认已安装对应的 DFP，并能在 Keil 中手动打开该工程"
        ),
        Some(code) if !matches!(code, 0 | 1) => {
            if keil_log_succeeded(log) {
                format!("Keil 报告 0 个错误，但 UV4 以退出码 {code} 结束")
            } else {
                format!("Keil 构建失败：UV4 退出码 {code}")
            }
        }
        // 退出码为 0 或 1 却走到这里，只可能是日志里没有 " - 0 Error(s)," 汇总行。
        Some(_) => "Keil 构建失败：日志中没有成功汇总行".into(),
        None => "Keil 构建进程被外部信号终止".into(),
    }
}

fn locate_ccs_server(selected: &Path, search_depth: u8) -> Result<PathBuf, String> {
    locate_tool(
        selected,
        "CCS",
        &["ccs-serverc.exe", "eclipsec.exe"],
        &["../eclipse/ccs-serverc.exe", "../eclipse/eclipsec.exe"],
        search_depth,
    )
}

fn locate_uv4(selected: &Path, search_depth: u8) -> Result<PathBuf, String> {
    locate_tool(selected, "Keil", &["UV4.exe"], &[], search_depth)
}

fn locate_tool(
    selected: &Path,
    name: &str,
    file_names: &[&str],
    special_candidates: &[&str],
    search_depth: u8,
) -> Result<PathBuf, String> {
    let expected = file_names.join(" 或 ");
    if selected.is_file() {
        return selected
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| {
                file_names
                    .iter()
                    .any(|name| value.eq_ignore_ascii_case(name))
            })
            .then(|| selected.to_path_buf())
            .ok_or_else(|| format!("{name} 路径无效：请选择 {expected} 或其上级目录"));
    }
    if !selected.is_dir() {
        return Err(format!("{name} 路径不存在：{}", selected.display()));
    }
    for candidate in special_candidates {
        let path = selected.join(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    find_tool_bounded(selected, file_names, search_depth)?.ok_or_else(|| {
        format!(
            "{name} 路径无效：在 {} 向下 {search_depth} 级未找到 {expected}",
            selected.display()
        )
    })
}

/// 在刚构建完的工程里找出 CCS 生成的构建目录（有 makefile + ccsObjs.opt 的那一层）。
///
/// 这里刻意不把 IO 错误往上抛：工程树里出现一个读不动的子目录（权限、正被杀毒软件占用、
/// 或者恰好在遍历途中被清掉）是常事，而我们要找的东西通常就在 `Debug/` 这一层。
/// 为了一个无关的子目录让整个构建校验失败，纯属自找麻烦——找不到时调用方自会报错。
///
/// 也刻意不跟随 junction / symlink：CCS 工程里常见指向 SDK 的链接，跟下去等于顺手
/// 把半个 `C:\ti` 走一遍，而构建产物一定是真目录。（这一点和 [`find_tool_bounded`] 相反，
/// 那边的搜索起点是用户选的安装目录，链接后面确实可能藏着工具本体。）
fn find_ccs_build_dir(root: &Path, depth: usize) -> Option<PathBuf> {
    fn visit(root: &Path, depth: usize, best: &mut Option<(SystemTime, PathBuf)>) {
        let makefile = root.join("makefile");
        if makefile.is_file() && root.join("ccsObjs.opt").is_file() {
            let modified = makefile
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(current, _)| modified > *current) {
                *best = Some((modified, root.to_path_buf()));
            }
        }
        if depth == 0 {
            return;
        }
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            if entry
                .file_type()
                .is_ok_and(|file_type| should_descend(&entry, &file_type, LinkPolicy::RealDirsOnly))
            {
                visit(&entry.path(), depth - 1, best);
            }
        }
    }

    let mut best = None;
    visit(root, depth, &mut best);
    best.map(|(_, path)| path)
}

fn find_imported_ccs_project(
    workspace: &Path,
    metadata: &Path,
    project_name: &str,
) -> Result<PathBuf, String> {
    [workspace, metadata]
        .into_iter()
        .map(|root| root.join(project_name))
        .find(|project| project.join(".project").is_file())
        .ok_or_else(|| format!("CCS 导入成功，但未找到临时工程：{project_name}"))
}

// CCS 把工程名同时用在工作区子目录和 .out 文件名中，长样例名容易触发 #10296。
const VALIDATION_PREFIX: &str = "tt-ccs-";
const CCS_METADATA: &str = "m";
const CCS_WORKSPACE: &str = "w";

fn temp_id() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|value| value.as_nanos() as u64)
        .unwrap_or_default()
}

fn validation_dir() -> PathBuf {
    let id = temp_id();
    std::env::temp_dir().join(format!("{VALIDATION_PREFIX}{id:016x}"))
}

fn is_validation_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    name.strip_prefix(VALIDATION_PREFIX)
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        || name
            .strip_prefix("ti-toolbox-ccs-validation-")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// 构建校验和转换用的中间目录动辄几百 MB。原先只在正常返回的路径上删，
/// 中途 `?` 早退或 panic 都会把它留在盘上，长期用下来能堆到几个 GB。
/// 交给 Drop 之后，无论怎么退出都会清掉；确实要保留时显式调用 [`ScopedDir::keep`]。
struct ScopedDir {
    path: PathBuf,
    keep: bool,
}

impl ScopedDir {
    fn create(path: PathBuf) -> Result<Self, String> {
        // 不接管同名的已有目录，否则 Drop 可能误删其他任务的文件。
        fs::create_dir(&path)
            .map_err(|error| format!("无法创建目录 {}：{error}", path.display()))?;
        Ok(Self { path, keep: false })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for ScopedDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// 上一次运行被强杀（或成功后前端没来得及调 cleanup_validation_copy）时留下的验证目录
/// 不会有人来收。每次开始新的 CCS 校验前扫一遍 %TEMP%，把一天以前的同前缀目录删掉。
/// 阈值取一天：正常流程里前端在几分钟内就会清理，不会误删还在用的目录。
fn sweep_stale_validation_dirs() {
    const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if !is_validation_dir(&entry.path()) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok());
        if age.is_some_and(|age| age > MAX_AGE) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn run_streaming_command(
    command: &mut Command,
    context: &mut BuildContext<'_>,
) -> Result<CommandResult, String> {
    fn forward<R: Read + Send + 'static>(stream: R, sender: mpsc::Sender<Vec<u8>>) {
        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            loop {
                let mut chunk = Vec::new();
                match reader.read_until(b'\n', &mut chunk) {
                    Ok(0) => break,
                    Ok(_) => {
                        if sender.send(chunk).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(format!("读取构建日志失败：{error}\n").into_bytes());
                        break;
                    }
                }
            }
        });
    }

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let (sender, receiver) = mpsc::channel();
    forward(
        child.stdout.take().ok_or("无法读取构建标准输出")?,
        sender.clone(),
    );
    forward(
        child.stderr.take().ok_or("无法读取构建错误输出")?,
        sender.clone(),
    );
    drop(sender);

    // CCS 会在等许可证、等一个已经死掉的子进程之类的情况下彻底卡住：管道既不出数据、
    // 也不关闭。这时按 `for bytes in receiver` 收就会永远阻塞，整个校验任务挂死，
    // 前端只剩一个转不完的「正在构建」，用户除了杀进程没有别的出路。
    //
    // 所以按「空闲时长」超时而不是总时长：只要还在往外吐日志就一直等（大工程编译几十分钟
    // 也正常），连续这么久一个字节都没有才判定卡死并杀掉子进程。
    // 取消是用户点一下按钮就该有反应的事，所以按这个间隔醒来查一次，而不是一觉睡到
    // IDLE_TIMEOUT——否则一个安静的构建最长要十分钟后才发现自己已经被取消了。
    let mut log = String::new();
    let mut idle_since = Instant::now();
    loop {
        if context.cancelled() {
            kill_process_tree(&mut child);
            return Err(BUILD_CANCELLED.into());
        }
        match receiver.recv_timeout(POLL_INTERVAL) {
            Ok(bytes) => {
                // gmake / armcl / eclipsec 在中文 Windows 上按控制台代码页（CP936）输出，
                // 不是 UTF-8。原先用 from_utf8_lossy，报错行里的文件路径整段变成 U+FFFD，
                // 用户看不出是哪个文件出的问题。判定用的标记串全是 ASCII，所以这只影响
                // 可读性、不影响成败结论——但可读性正是这个日志存在的意义。
                //
                // 转发线程是按 `read_until(b'\n')` 逐行送的，块边界一定落在换行符上，
                // 不会把一个多字节字符从中间切开，所以这里逐块解码是安全的。
                let chunk = decode_console_bytes(&bytes);
                context.emit(&chunk);
                log.push_str(&chunk);
                idle_since = Instant::now();
            }
            // 关闭输出管道不等于进程已退出。断开后 recv_timeout 会立即返回，需主动休眠。
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                    return Ok(CommandResult { status, log });
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if idle_since.elapsed() >= IDLE_TIMEOUT {
            kill_process_tree(&mut child);
            return Err(format!(
                "构建进程已经 {} 分钟没有任何输出，判定为卡死并已强制结束",
                IDLE_TIMEOUT.as_secs() / 60
            ));
        }
    }
}

pub fn convert_project(request: &ConversionRequest) -> Result<ConversionReport, String> {
    let original = Path::new(&request.project_path);
    let project_path = request
        .validated_project_path
        .as_deref()
        .map(Path::new)
        .unwrap_or(original);
    let sdk_path = Path::new(&request.sdk_path);
    let pack_path = Path::new(&request.pack_path);
    let output_path = Path::new(&request.output_path);
    let inspection = inspect_project_as(project_path, request.project_kind)?;
    // 业务规则复核，不只靠前端那两处 if：CCS 的普通编译不会报告未使用 section 里的
    // Error，而那些符号转到 Keil 之后仍会参与链接——没过严格验证就转，交付的是一个
    // 注定链接失败的工程，而用户会以为是转换工具的问题。
    // Keil → CCS 方向不强制：那边的构建验证是可选的，前端会弹窗让用户确认风险。
    if inspection.kind == ProjectKind::Ccs && !request.source_validated {
        return Err(
            "CCS → Keil 转换前必须先通过 CCS 严格构建验证：普通编译不会报告未使用 section 中的 Error，\
             而这些符号转换到 Keil 后仍会参与链接。请先执行「构建验证」，通过后再转换。"
                .into(),
        );
    }
    check_output_location(original, output_path)?;
    if project_path != original {
        check_output_location(project_path, output_path)?;
    }
    let resources = if inspection.kind == ProjectKind::Ccs {
        let resources = validate_resources(sdk_path, pack_path)?;
        if !resources
            .devices
            .iter()
            .any(|device| device == &inspection.device)
        {
            return Err(format!("所选 Pack 不支持器件 {}", inspection.device));
        }
        Some(resources)
    } else {
        validate_sdk(sdk_path)?;
        None
    };
    let template_root = sdk_path
        .join("examples/nortos")
        .join(format!("LP_{}", inspection.device))
        .join("driverlib/empty");
    if !template_root.is_dir() {
        return Err(format!(
            "SDK 中没有 {} 的官方 NoRTOS empty 模板",
            inspection.device
        ));
    }
    ensure_output_available(output_path)?;
    // 转换先写进一个同级的隐藏暂存目录，最后整体改名过去，避免半成品被当成结果。
    // 交给 ScopedDir 之后，中途任何一步 `?` 早退都会把暂存目录带走——原先只在
    // 生成阶段失败时删，列文件、腾出输出目录、改名这三步失败都会把几百 MB 留在盘上。
    let mut staging = ScopedDir::create(staging_path(output_path))?;
    let staging_dir = staging.path().to_path_buf();
    let (copied, copy_warnings) = copy_project_sources(project_path, &inspection, &staging_dir)?;
    let (mut generated_files, mut warnings) = match inspection.kind {
        ProjectKind::Ccs => generate_keil(
            &inspection,
            resources.as_ref().unwrap(),
            request,
            project_path,
            &template_root,
            &staging_dir,
            &copied,
        )?,
        ProjectKind::Keil => generate_ccs(&inspection, &template_root, &staging_dir, &copied)?,
    };
    generated_files.extend(list_relative_files(&staging_dir)?);
    dedup(&mut generated_files);
    // 顺序：解析阶段的警告最靠前，然后是复制阶段跳过的文件，最后才是生成阶段的说明。
    warnings.splice(0..0, copy_warnings);
    warnings.splice(0..0, inspection.warnings.clone());
    if output_path.exists() {
        // 必须是 remove_dir 而不是 remove_dir_all：这里要腾出的只可能是一个空目录
        // （非空的在 ensure_output_available 就被挡了）。用 remove_dir_all 的话，万一
        // 那道检查被改坏、或者用户在检查之后往目录里放了东西，就会静默删光用户的内容。
        // 保持「只删得动空目录」，让这一步在意外情况下如实报错，是有意为之的第二道防线。
        fs::remove_dir(output_path).map_err(|error| format!("无法使用空输出目录：{error}"))?;
    }
    fs::rename(&staging_dir, output_path).map_err(|error| format!("无法完成输出：{error}"))?;
    // 暂存目录已经改名成最终输出目录，再让 Drop 去删就是把刚交付的结果一起删掉。
    staging.keep();
    Ok(ConversionReport {
        source_kind: inspection.kind,
        target_kind: inspection.target_kind,
        device: inspection.device,
        output_path: output_path.to_string_lossy().into_owned(),
        generated_files,
        warnings,
    })
}

#[derive(Debug, Clone)]
struct CopiedFile {
    relative: String,
    group: String,
    file_type: String,
    /// 见 [`ProjectFile::excluded`]：源工程里显式排除出构建的文件，目标工程里同样标记。
    excluded: bool,
}

/// 输出可能还不存在。先解析最近的已存在父目录，避免通过 junction 写回源工程，
/// 也避免在拒绝转换之前就创建了多层空目录。
fn check_output_location(project: &Path, output: &Path) -> Result<(), String> {
    let project = std::path::absolute(project).map_err(|e| format!("无法定位源工程：{e}"))?;
    let root = if project.is_file() {
        project.parent().ok_or("无法确定源工程目录")?
    } else {
        &project
    };
    let root = root
        .canonicalize()
        .map_err(|e| format!("无法定位源工程目录：{e}"))?;
    let output = std::path::absolute(output).map_err(|e| format!("无法定位输出目录：{e}"))?;
    output.parent().ok_or("不能将磁盘根目录用作输出目录")?;
    // 目标本身和暂存目录所在的父级都要检查，二者有可能通过链接指向不同位置。
    for path in output.ancestors() {
        match path.canonicalize() {
            Ok(real) if real.starts_with(&root) => {
                return Err("输出目录不能位于源工程内，请选择源工程之外的空目录".into());
            }
            Ok(_) if path != output => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("无法定位输出目录：{e}")),
        }
    }
    Err("找不到输出目录的父目录".into())
}

fn ensure_output_available(output: &Path) -> Result<(), String> {
    if !output.exists() {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("无法创建输出目录：{error}"))?;
        }
        return Ok(());
    }
    if !output.is_dir() {
        return Err("输出路径已存在且不是目录".into());
    }
    if fs::read_dir(output)
        .map_err(|error| error.to_string())?
        .next()
        .is_some()
    {
        return Err("输出目录必须为空，工具不会覆盖已有文件".into());
    }
    Ok(())
}

fn staging_path(output: &Path) -> PathBuf {
    let id = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("project");
    output
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!(".{name}.ti-toolbox-{id}"))
}

fn source_basename(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

// 只替换 SDK 的启动文件，保留 startup_check.c、startup_tools/ 下的业务代码。
fn is_mspm0_startup(name: &str) -> bool {
    name.starts_with("startup_mspm0")
        && ["_ticlang.c", "_uvision.s", "_gcc.c", "_iar.c"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn copy_project_sources(
    project_path: &Path,
    inspection: &ProjectInspection,
    output: &Path,
) -> Result<(Vec<CopiedFile>, Vec<String>), String> {
    let root = if project_path.is_dir() {
        project_path
    } else {
        project_path.parent().ok_or("无法确定源工程目录")?
    };
    // 循环不变量：.uvprojx 的位置和边界目录对整次转换是常量，在循环里算等于
    // 每个文件重跑一次深度 3 的 DFS 加三次 canonicalize。
    let resolver = SourceResolver::new(project_path, root, inspection.kind)?;
    let mut copied = Vec::new();
    // 跳过的文件必须被记下来。原先是 `if !source.is_file() { continue; }` 无声吞掉，
    // 只有一个文件都没复制成功时才会报错——别人发来的工程相对层级对不上时，转换
    // 报「成功」但少一批 .c，用户要到链接报未定义符号才发现。
    let mut missing = Vec::new();
    let mut outside = Vec::new();
    let mut attempted_sources = 0usize;
    let mut missing_sources = 0usize;
    let regenerate_sysconfig = inspection.target_kind == ProjectKind::Ccs
        && inspection.files.iter().any(|file| {
            file.file_type == "syscfg"
                && !file.excluded
                && matches!(resolver.resolve(&file.path), ResolvedSource::Found(_))
        });
    for file in &inspection.files {
        let name = source_basename(&file.path);
        if is_mspm0_startup(&name) {
            continue;
        }
        if regenerate_sysconfig
            && matches!(name.as_str(), "ti_msp_dl_config.c" | "ti_msp_dl_config.h")
        {
            continue;
        }
        if file.file_type != "header" {
            attempted_sources += 1;
        }
        let source = match resolver.resolve(&file.path) {
            ResolvedSource::Found(path) => path,
            ResolvedSource::Missing => {
                missing.push(file.path.clone());
                if file.file_type != "header" {
                    missing_sources += 1;
                }
                continue;
            }
            ResolvedSource::Outside(path) => {
                outside.push(format!("{} → {}", file.path, path.display()));
                continue;
            }
        };
        let relative = safe_source_path(&file.path);
        let target = output.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建目录 {}：{error}", parent.display()))?;
        }
        fs::copy(&source, &target)
            .map_err(|error| format!("复制 {} 失败：{error}", source.display()))?;
        copied.push(CopiedFile {
            relative: relative.to_string_lossy().replace('\\', "/"),
            group: file.group.clone(),
            file_type: file.file_type.clone(),
            excluded: file.excluded,
        });
    }
    let mut sysconfig_warnings = Vec::new();
    if inspection.kind == ProjectKind::Ccs && inspection.target_kind == ProjectKind::Keil {
        sysconfig_warnings = include_ccs_sysconfig_outputs(root, output, &mut copied)?;
    }
    if copied.is_empty() {
        return Err("源工程没有可转换的 C/C++、头文件、汇编或 SysConfig 文件".into());
    }

    let mut warnings = sysconfig_warnings;
    if !outside.is_empty() {
        warnings.push(format!(
            "以下文件在工程描述里指向工程目录之外，出于安全考虑未复制：{}",
            preview_list(&outside)
        ));
    }
    if !missing.is_empty() {
        warnings.push(format!(
            "以下 {} 个文件在工程里列出但磁盘上不存在，已跳过：{}",
            missing.len(),
            preview_list(&missing)
        ));
    }
    // 少几个头文件还能救，少一大半源文件就是工程层级对不上，转出来必然链接失败。
    // 与其交付一个「转换成功」的残缺工程，不如当场停下来说清楚。
    //
    // 只统计「找不到」的，不算越界被拒的：后者是安全策略主动挡下的正常结果，工程本身
    // 的层级没有问题——把两者混在一起，一个引用了共享驱动目录的正常工程会被误判成
    // 「解压层级不对」而整个转换失败。越界另有单独的警告说明。
    //
    // 另外要求至少缺 3 个：小工程里少一个文件是常事（被注释掉的实验代码、换了名字忘了
    // 从 Group 里删），一个 3 文件的工程少 1 个就到 33%，光看比例会把它误判成灾难。
    // 分子分母必须用同一个判据。原先分母按 `file_type != "header"` 数、分子按 `.h`
    // 后缀数——`.hpp` 在分母里算头文件、在分子里算源文件，比值甚至可能大于 1。
    // 现在两边都在循环里按 file_type 累加，见上面的 attempted_sources / missing_sources。
    if missing_sources >= 3 && missing_sources * 10 > attempted_sources * 3 {
        return Err(format!(
            "源工程里有 {missing_sources}/{attempted_sources} 个源文件无法定位，转换结果不会完整。\
             通常是工程被移动过或压缩包解压层级不对；请确认选择的是包含工程文件的那一层目录。\
             缺失清单：{}",
            preview_list(&missing)
        ));
    }
    Ok((copied, warnings))
}

/// 警告里最多列前几项：一个工程可能缺几十个文件，全列出来会把界面刷爆。
fn preview_list(values: &[String]) -> String {
    const MAX: usize = 8;
    if values.len() <= MAX {
        return values.join("、");
    }
    format!("{}… 等共 {} 项", values[..MAX].join("、"), values.len())
}

fn include_ccs_sysconfig_outputs(
    project_root: &Path,
    output: &Path,
    copied: &mut Vec<CopiedFile>,
) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    let requires_sysconfig = copied.iter().any(|file| file.file_type == "syscfg")
        || copied.iter().any(|file| {
            matches!(file.file_type.as_str(), "source" | "header")
                && fs::read_to_string(output.join(&file.relative))
                    .is_ok_and(|content| content.contains("ti_msp_dl_config.h"))
        });
    if !requires_sysconfig {
        return Ok(warnings);
    }

    for (name, file_type) in [
        ("ti_msp_dl_config.h", "header"),
        ("ti_msp_dl_config.c", "source"),
    ] {
        // 工程自带这个文件时，原先只就地打个补丁就 continue，把它留在原来的相对位置。
        // 但 generate_keil 无条件把 BeforeMake 配成 `-o "$Psrc\generated"`，而
        // src/generated 又不在 IncludePath 里——用户在 Keil 里改了引脚、SysConfig 确实
        // 重新生成了配置，编译的却还是老位置那份旧副本，而且没有任何报错。
        // 统一挪到 src/generated，让 Groups、IncludePath 和 -o 三者指向同一处。
        if let Some(index) = copied.iter().position(|file| {
            Path::new(&file.relative)
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(name))
        }) {
            let current = copied[index].relative.clone();
            let desired = format!("src/generated/{name}");
            if !current.eq_ignore_ascii_case(&desired) {
                let from = output.join(&current);
                let to = output.join(&desired);
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| format!("无法创建 {}：{error}", parent.display()))?;
                }
                fs::rename(&from, &to).map_err(|error| {
                    format!("无法把 {} 移动到 {}：{error}", from.display(), to.display())
                })?;
                copied[index].relative = desired;
            }
            if name.eq_ignore_ascii_case("ti_msp_dl_config.h") {
                warnings.extend(make_sysconfig_header_armclang_compatible(
                    &output.join(&copied[index].relative),
                )?);
            }
            continue;
        }
        let source = find_generated_sysconfig_file(project_root, name)?.ok_or_else(|| {
            format!("工程使用 SysConfig，但未找到 {name}；请先在 CCS 中构建一次工程，再重新转换")
        })?;
        let relative = PathBuf::from("src/generated").join(name);
        let target = output.join(&relative);
        fs::create_dir_all(target.parent().unwrap()).map_err(|error| error.to_string())?;
        fs::copy(&source, &target)
            .map_err(|error| format!("复制 {} 失败：{error}", source.display()))?;
        if name.eq_ignore_ascii_case("ti_msp_dl_config.h") {
            warnings.extend(make_sysconfig_header_armclang_compatible(&target)?);
        }
        copied.push(CopiedFile {
            relative: relative.to_string_lossy().replace('\\', "/"),
            group: "SysConfig".into(),
            file_type: file_type.into(),
            // SysConfig 生成的配置必须参与构建，否则工程链接不起来。
            excluded: false,
        });
    }
    Ok(warnings)
}

/// 给 SysConfig 生成的头文件打 ArmClang 兼容补丁。
///
/// 返回一条可选的警告：补不上时**不再让整个转换失败**。原先匹配不到字面量
/// `defined(__GNUC__)` 就返回 Err 一路冒泡终止 convert_project，用户只得到一句
/// 「无法自动兼容 ArmClang」，连个「跳过继续」的出路都没有——而 SysConfig 换个版本
/// 把它写成 `#elif defined (__GNUC__)`（`defined` 和括号之间多一个空格）就会中招。
/// 现在容忍这处空白，实在匹配不上就降级成警告，让用户自己去改那一行。
fn make_sysconfig_header_armclang_compatible(header: &Path) -> Result<Option<String>, String> {
    let content = fs::read_to_string(header)
        .map_err(|error| format!("无法读取 {}：{error}", header.display()))?;
    if !content.contains("SYSCONFIG_WEAK")
        || content.contains("defined(__clang__)")
        || content.contains("defined(__ARMCC_VERSION)")
    {
        return Ok(None);
    }
    // `defined` 与 `(` 之间允许有空白；只替换第一处，后面的分支不动。
    let Some((start, len)) = find_defined_gnuc(&content) else {
        return Ok(Some(format!(
            "{} 里的 SYSCONFIG_WEAK 不是预期的写法，未能自动加上 ArmClang 分支；\
             如果 Keil 构建报 SYSCONFIG_WEAK 未定义，请手动把该行的 __GNUC__ 判断改成 \
             `defined(__GNUC__) || defined(__clang__) || defined(__ARMCC_VERSION)`",
            header.display()
        )));
    };
    let mut updated = String::with_capacity(content.len() + 48);
    updated.push_str(&content[..start]);
    updated.push_str("defined(__GNUC__) || defined(__clang__) || defined(__ARMCC_VERSION)");
    updated.push_str(&content[start + len..]);
    fs::write(header, updated)
        .map_err(|error| format!("无法更新 {}：{error}", header.display()))?;
    Ok(None)
}

/// 找第一处 `defined` + 可选空白 + `(__GNUC__)`，返回起始下标和整段长度。
fn find_defined_gnuc(content: &str) -> Option<(usize, usize)> {
    let mut search = 0;
    while let Some(offset) = content[search..].find("defined") {
        let start = search + offset;
        let rest = &content[start + "defined".len()..];
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if rest[spaces..].starts_with("(__GNUC__)") {
            return Some((start, "defined".len() + spaces + "(__GNUC__)".len()));
        }
        search = start + "defined".len();
    }
    None
}

fn find_generated_sysconfig_file(root: &Path, name: &str) -> Result<Option<PathBuf>, String> {
    for candidate in [
        root.join(name),
        root.join("Debug/syscfg").join(name),
        root.join("Release/syscfg").join(name),
        root.join("debug/syscfg").join(name),
        root.join("release/syscfg").join(name),
    ] {
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
    }
    find_named_file(root, name, 4)
}

/// 源文件路径的解析结果。
///
/// 原先这个函数在两条候选都不存在时仍返回 `Ok(直接拼出来的路径)`，调用方再用
/// `if !source.is_file() { continue; }` 无声跳过——别人发来的工程相对层级对不上时，
/// 转换会「成功」但少一批 .c，用户拿到手才发现链接报未定义符号。现在把「没找到」和
/// 「越界」都变成显式结果，交给调用方汇总成警告。
enum ResolvedSource {
    Found(PathBuf),
    Missing,
    /// 解析出的真实路径落在工程目录之外。
    Outside(PathBuf),
}

/// 把工程描述文件里的相对路径解析成磁盘上的真实文件，并挡住逃出工程目录的路径。
///
/// `relative` 来自不可信输入：Keil 侧是 `.uvprojx` 的 `<FilePath>`，CCS 侧是
/// `.projectspec` 的 `path`。Windows 上 `root.join("C:\\...")` 会整体替换成那个绝对
/// 路径，`..\` 也照常上行——别人发来的工程可以借此让转换把磁盘上任意 .c/.h 收进输出，
/// 用户再把结果打包发回去。写侧的 `safe_source_path` 只决定落盘位置，拦不住读侧。
/// 源文件解析器：把「在哪些目录下找、越界算到哪」这些**整次转换都不变**的东西
/// 预先算好一次。
///
/// 这些原本算在 `resolve_source_file` 里，也就是**每个文件**都要：在 Keil 方向重跑
/// 一次深度 3 的 DFS 去定位 `.uvprojx`（工程里有 `Objects/` 时那是上千次 syscall），
/// 外加三次 `canonicalize`。一个几百文件的工程要为此多付几万次目录调用。
struct SourceResolver {
    /// 候选目录，按优先级排列：先在工程根下找，再在 .uvprojx 所在目录下找。
    search_roots: Vec<PathBuf>,
    /// 允许落在其中的真实目录（已 canonicalize）。空表示不做边界检查。
    boundaries: Vec<PathBuf>,
}

impl SourceResolver {
    fn new(selected: &Path, root: &Path, kind: ProjectKind) -> Result<Self, String> {
        // Keil 工程的相对路径是相对 .uvprojx 所在目录的，用户却可能选了它的上级目录，
        // 所以这两个根都算合法边界。
        let mut allowed = vec![root.to_path_buf()];
        let mut search_roots = vec![root.to_path_buf()];
        if kind == ProjectKind::Keil {
            let uvprojx = if selected.is_file() {
                selected.to_path_buf()
            } else {
                find_project_file(selected, "uvprojx", 3)?.ok_or("未找到 Keil 工程文件")?
            };
            if let Some(parent) = uvprojx.parent() {
                allowed.push(parent.to_path_buf());
                search_roots.push(parent.to_path_buf());
                // .uvprojx 通常住在工程根下的 keil\ 子目录里，源文件放在上一层，用
                // `..\empty.c` 引用——TI SDK 自带的样例就是这个布局。用户和无方向提示的
                // 自动化调用仍可能直接选择 keil\，因此这一层必须是合法边界。
                //
                // 只放行一层：`..\empty.c` 可以，`..\..\..\secret.c` 和绝对路径仍然被挡。
                if let Some(grandparent) = parent.parent() {
                    allowed.push(grandparent.to_path_buf());
                }
            }
        }
        Ok(Self {
            search_roots,
            boundaries: allowed
                .iter()
                .filter_map(|path| path.canonicalize().ok())
                .collect(),
        })
    }

    fn resolve(&self, relative: &str) -> ResolvedSource {
        let mut outside = None;
        for base in &self.search_roots {
            let candidate = base.join(relative);
            if !candidate.is_file() {
                continue;
            }
            // canonicalize 会解开 `..` 和符号链接，逃逸判断必须在解开之后做。
            let Ok(resolved) = candidate.canonicalize() else {
                continue;
            };
            if self.boundaries.is_empty()
                || self
                    .boundaries
                    .iter()
                    .any(|root| resolved.starts_with(root))
            {
                return ResolvedSource::Found(candidate);
            }
            outside.get_or_insert(resolved);
        }
        match outside {
            Some(path) => ResolvedSource::Outside(path),
            None => ResolvedSource::Missing,
        }
    }
}

fn safe_source_path(path: &str) -> PathBuf {
    let mut safe = PathBuf::from("src");
    let mut external = false;
    for component in Path::new(path).components() {
        match component {
            Component::Normal(value) => safe.push(value),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => external = true,
            Component::CurDir => {}
        }
    }
    if external {
        let tail = safe.strip_prefix("src").unwrap_or(&safe).to_path_buf();
        PathBuf::from("src/external").join(tail)
    } else {
        safe
    }
}

/// 只从本次 CCS 构建的 SysConfig 清单选择 SDK 库。保留 MathACL/RTS 和器件子目录，
/// 不把 TI Clang 的二进制或工程里指定的任意链接参数传给 Keil。
fn keil_sdk_libraries(project: &Path, sdk: &Path) -> Result<Vec<PathBuf>, String> {
    let root = if project.is_file() {
        project.parent().ok_or("无法确定 CCS 工程目录")?
    } else {
        project
    };
    let Some(build) = find_ccs_build_dir(root, 4) else {
        return Ok(Vec::new());
    };
    let manifest = build.join("device.cmd.genlibs");
    let text = match fs::read_to_string(&manifest) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("无法读取 {}：{e}", manifest.display())),
    };
    let mut libraries = Vec::new();
    for line in text.lines() {
        let Some(arg) = line.trim().strip_prefix("-l") else {
            continue;
        };
        let path = arg.trim().trim_matches('"').replace('\\', "/");
        let Some((module, file)) = path.split_once("/lib/ticlang/") else {
            continue;
        };
        if !module.starts_with("ti/") || !file.ends_with(".a") || module == "ti/driverlib" {
            continue;
        }
        if !path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }) {
            return Err(format!("device.cmd.genlibs 中的 SDK 库路径无效：{path}"));
        }
        let library = sdk.join("source").join(module).join("lib/keil").join(file);
        if !library.is_file() {
            return Err(format!(
                "SDK 缺少对应的 Keil 库：{}，请检查所选 SDK 版本",
                library.display()
            ));
        }
        if !libraries.contains(&library) {
            libraries.push(library);
        }
    }
    Ok(libraries)
}

fn generate_keil(
    inspection: &ProjectInspection,
    resources: &ResourceInfo,
    request: &ConversionRequest,
    project_path: &Path,
    template_root: &Path,
    output: &Path,
    copied: &[CopiedFile],
) -> Result<(Vec<String>, Vec<String>), String> {
    let sdk_path = Path::new(&request.sdk_path);
    let sysconfig_path = Path::new(&request.sysconfig_path);
    let template_dir = template_root.join("keil");
    let template = find_first_file(&template_dir, "uvprojx")?.ok_or("SDK 模板缺少 .uvprojx")?;
    let text = fs::read_to_string(&template)
        .map_err(|error| format!("无法读取 Keil 模板 {}：{error}", template.display()))?;
    let mut xml =
        Element::parse(text.as_bytes()).map_err(|error| format!("Keil 模板无法解析：{error}"))?;
    let project_name = normalized_project_name(&inspection.name, "keil");
    set_element_text(&mut xml, "TargetName", &project_name)?;
    set_element_text(&mut xml, "OutputName", &project_name)?;
    set_element_text(&mut xml, "LayName", &project_name).ok();
    set_element_text(&mut xml, "Device", &inspection.device)?;
    set_pack_id(
        &mut xml,
        &format!(
            "TexasInstruments.{}.{}",
            resources.pack_name, resources.pack_version
        ),
    )?;

    let mut defines = inspection.defines.clone();
    defines.push(format!("__{}__", inspection.device));
    dedup(&mut defines);
    set_element_text(&mut xml, "Define", &defines.join(";"))?;

    let mut include_paths = BTreeSet::from([".".to_string(), "src".to_string()]);
    for file in copied {
        if let Some(parent) = Path::new(&file.relative).parent() {
            include_paths.insert(parent.to_string_lossy().replace('\\', "/"));
        }
    }
    include_paths.insert(sdk_path.join("source").to_string_lossy().replace('/', "\\"));
    include_paths.insert(
        sdk_path
            .join("source/third_party/CMSIS/Core/Include")
            .to_string_lossy()
            .replace('/', "\\"),
    );
    let compiler_options = find_element_mut(&mut xml, "Cads").ok_or("Keil 模板缺少 Cads")?;
    set_element_text(
        compiler_options,
        "IncludePath",
        &include_paths.into_iter().collect::<Vec<_>>().join(";"),
    )?;

    let startup = find_named_source(&template_dir, "startup_", &["s", "asm"])?;
    let scatter = find_first_file(&template_dir, "sct")?.ok_or("SDK 模板缺少 .sct")?;
    let startup_name = startup
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("启动文件名无效")?;
    let scatter_name = scatter
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("链接脚本名无效")?;
    fs::copy(&startup, output.join(startup_name))
        .map_err(|error| format!("无法复制启动文件 {}：{error}", startup.display()))?;
    fs::copy(&scatter, output.join(scatter_name))
        .map_err(|error| format!("无法复制分散加载文件 {}：{error}", scatter.display()))?;
    set_element_text(&mut xml, "ScatterFile", &format!("./{scatter_name}"))?;

    let mut libraries = Vec::new();
    if let Some(library) = element_text(&xml, "Misc") {
        let resolved = template_dir.join(library.replace('\\', "/"));
        libraries.push(resolved.canonicalize().unwrap_or(resolved));
    }
    libraries.extend(keil_sdk_libraries(project_path, sdk_path)?);
    if !libraries.is_empty() {
        let inputs = libraries
            .iter()
            .map(|p| format!("\"{}\"", keil_windows_path(p)))
            .collect::<Vec<_>>()
            .join(" ");
        set_element_text(&mut xml, "Misc", &inputs)?;
    }
    replace_keil_groups(&mut xml, copied, startup_name)?;

    let mut warnings = Vec::new();
    if let Some(syscfg) = copied.iter().find(|file| file.file_type == "syscfg") {
        if sysconfig_path.join("sysconfig_cli.bat").is_file() {
            configure_keil_sysconfig_build(
                &mut xml,
                sdk_path,
                sysconfig_path,
                Path::new(&syscfg.relative),
            )?;
        } else {
            let before_make =
                find_element_mut(&mut xml, "BeforeMake").ok_or("Keil 模板缺少 BeforeMake")?;
            set_element_text(before_make, "RunUserProg1", "0")?;
            warnings.push(
                "已保留 SysConfig 及生成文件，但未找到 sysconfig_cli.bat；修改 .syscfg 后需手动重新生成"
                    .into(),
            );
        }
    }
    let project_file = format!("{project_name}.uvprojx");
    write_xml(&xml, &output.join(&project_file))?;
    Ok((
        vec![project_file, startup_name.into(), scatter_name.into()],
        warnings,
    ))
}

fn configure_keil_sysconfig_build(
    xml: &mut Element,
    sdk_path: &Path,
    sysconfig_path: &Path,
    syscfg_relative: &Path,
) -> Result<(), String> {
    let cli = sysconfig_path
        .join("sysconfig_cli.bat")
        .canonicalize()
        .map_err(|error| format!("无法定位 sysconfig_cli.bat：{error}"))?;
    let product = sdk_path
        .join(".metadata/product.json")
        .canonicalize()
        .map_err(|error| format!("无法定位 SDK product.json：{error}"))?;
    let syscfg = keil_windows_path(syscfg_relative);
    let command = format!(
        "cmd.exe /D /C \"\"{}\" -o \"$Psrc\\generated\" -s \"{}\" --compiler keil \"$P{syscfg}\"\"",
        keil_windows_path(&cli),
        keil_windows_path(&product),
    );
    let before_make = find_element_mut(xml, "BeforeMake").ok_or("Keil 模板缺少 BeforeMake")?;
    set_element_text(before_make, "RunUserProg1", "1")?;
    set_element_text(before_make, "UserProg1Name", &command)
}

fn keil_windows_path(path: &Path) -> String {
    let value = path.to_string_lossy().replace('/', "\\");
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = value.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        value
    }
}

fn generate_ccs(
    inspection: &ProjectInspection,
    template_root: &Path,
    output: &Path,
    copied: &[CopiedFile],
) -> Result<(Vec<String>, Vec<String>), String> {
    let template_dir = template_root.join("ticlang");
    let template = find_first_file(&template_dir, "projectspec")?
        .ok_or("SDK 模板缺少 TI Clang .projectspec")?;
    let text = fs::read_to_string(&template)
        .map_err(|error| format!("无法读取 CCS 模板 {}：{error}", template.display()))?;
    let mut xml =
        Element::parse(text.as_bytes()).map_err(|error| format!("CCS 模板无法解析：{error}"))?;
    let project_name = normalized_project_name(&inspection.name, "ccs");
    let project = find_element_mut(&mut xml, "project").ok_or("CCS 模板缺少 project 节点")?;
    project
        .attributes
        .insert("title".into(), inspection.name.clone());
    project
        .attributes
        .insert("name".into(), project_name.clone());
    project
        .attributes
        .insert("device".into(), inspection.device.clone());

    let mut options = project
        .attributes
        .get("compilerBuildOptions")
        .cloned()
        .unwrap_or_default();
    for define in &inspection.defines {
        options.push_str(&format!("\n            -D{define}"));
    }
    let mut include_dirs = BTreeSet::new();
    for file in copied {
        if let Some(parent) = Path::new(&file.relative).parent() {
            include_dirs.insert(parent.to_string_lossy().replace('\\', "/"));
        }
    }
    for directory in include_dirs {
        options.push_str(&format!("\n            -I${{PROJECT_ROOT}}/{directory}"));
    }
    project
        .attributes
        .insert("compilerBuildOptions".into(), options);
    project
        .children
        .retain(|node| !matches!(node, XMLNode::Element(element) if element.name == "file"));
    let mut opened = false;
    for file in copied {
        let mut element = Element::new("file");
        element
            .attributes
            .insert("path".into(), file.relative.clone());
        element.attributes.insert("action".into(), "copy".into());
        // 原先无条件写 "false"，把源工程里显式排除的文件强行拉进构建——互斥实现
        // （lcd_st7789.c / lcd_ili9341.c 这种）会一起编译，链接报重复定义。
        element
            .attributes
            .insert("excludeFromBuild".into(), file.excluded.to_string());
        let open = !opened && file.file_type == "source";
        element
            .attributes
            .insert("openOnCreation".into(), open.to_string());
        opened |= open;
        if file.file_type != "syscfg" {
            if let Some(parent) = Path::new(&file.relative).parent() {
                element.attributes.insert(
                    "targetDirectory".into(),
                    parent.to_string_lossy().replace('\\', "/"),
                );
            }
        }
        project.children.push(XMLNode::Element(element));
    }
    if let Some(context) = find_element_mut(&mut xml, "context") {
        context
            .attributes
            .insert("deviceId".into(), inspection.device.clone());
    }
    let project_file = format!("{project_name}.projectspec");
    write_xml(&xml, &output.join(&project_file))?;
    Ok((
        vec![project_file],
        vec!["Keil 的 Scatter 文件、下载器和 ArmClang 专属参数未写入 CCS；CCS 将使用所选 SDK 的 TI Clang 官方配置".into()],
    ))
}

fn replace_keil_groups(
    xml: &mut Element,
    copied: &[CopiedFile],
    startup_name: &str,
) -> Result<(), String> {
    let groups = find_element_mut(xml, "Groups").ok_or("Keil 模板缺少 Groups")?;
    groups.children.clear();
    let mut by_group: BTreeMap<String, Vec<&CopiedFile>> = BTreeMap::new();
    for file in copied {
        by_group.entry(file.group.clone()).or_default().push(file);
    }
    by_group.entry("Device".into()).or_default();
    for (name, files) in by_group {
        let mut group = Element::new("Group");
        group
            .children
            .push(XMLNode::Element(text_element("GroupName", &name)));
        let mut list = Element::new("Files");
        for file in files {
            list.children.push(XMLNode::Element(keil_file_element(
                Path::new(&file.relative)
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or(&file.relative),
                &file.relative,
                keil_file_type(&file.relative, &file.file_type),
                file.excluded,
            )));
        }
        if name == "Device" {
            // 启动文件是从 SDK 模板带过来的，必然参与构建。
            list.children.push(XMLNode::Element(keil_file_element(
                startup_name,
                startup_name,
                "2",
                false,
            )));
        }
        group.children.push(XMLNode::Element(list));
        groups.children.push(XMLNode::Element(group));
    }
    Ok(())
}

fn keil_file_element(name: &str, path: &str, file_type: &str, excluded: bool) -> Element {
    let mut file = Element::new("File");
    file.children
        .push(XMLNode::Element(text_element("FileName", name)));
    file.children
        .push(XMLNode::Element(text_element("FileType", file_type)));
    file.children.push(XMLNode::Element(text_element(
        "FilePath",
        &path.replace('/', "\\"),
    )));
    // 只有被排除的文件才写这段。Keil 自己也只给改过的条目写 <IncludeInBuild>，
    // 给每个文件都塞一份会让生成的 .uvprojx 和 Keil 手写的差异变大、不好 diff。
    if excluded {
        let mut common = Element::new("CommonProperty");
        common
            .children
            .push(XMLNode::Element(text_element("IncludeInBuild", "0")));
        let mut option = Element::new("FileOption");
        option.children.push(XMLNode::Element(common));
        file.children.push(XMLNode::Element(option));
    }
    file
}

fn keil_file_type(path: &str, kind: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "s" | "asm") {
        "2"
    } else if kind == "source" {
        "1"
    } else {
        "5"
    }
}

fn set_pack_id(xml: &mut Element, pack_id: &str) -> Result<(), String> {
    if let Some(element) = find_element_mut(xml, "PackID") {
        set_text(element, pack_id);
        return Ok(());
    }
    let common =
        find_element_mut(xml, "TargetCommonOption").ok_or("Keil 模板缺少 TargetCommonOption")?;
    let position = common
        .children
        .iter()
        .position(|node| matches!(node, XMLNode::Element(element) if element.name == "Vendor"))
        .map(|index| index + 1)
        .unwrap_or(0);
    common
        .children
        .insert(position, XMLNode::Element(text_element("PackID", pack_id)));
    Ok(())
}

fn find_named_source(root: &Path, prefix: &str, extensions: &[&str]) -> Result<PathBuf, String> {
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        if name.starts_with(prefix)
            && extensions
                .iter()
                .any(|item| extension.eq_ignore_ascii_case(item))
        {
            return Ok(path);
        }
    }
    Err(format!("SDK 模板缺少 {prefix}* 启动文件"))
}

fn normalized_project_name(name: &str, suffix: &str) -> String {
    let base: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if base.to_ascii_lowercase().ends_with(&format!("_{suffix}")) {
        base
    } else {
        format!("{base}_{suffix}")
    }
}

pub fn inspect_project(path: &Path) -> Result<ProjectInspection, String> {
    inspect_project_as(path, None)
}

pub fn inspect_project_as(
    path: &Path,
    project_kind: Option<ProjectKind>,
) -> Result<ProjectInspection, String> {
    match project_kind.map_or_else(|| detect_project(path), Ok)? {
        ProjectKind::Ccs => inspect_ccs(path),
        ProjectKind::Keil => inspect_keil(path),
    }
}

fn find_ccs_projectspec(path: &Path) -> Result<Option<PathBuf>, String> {
    if let Some(project) = find_project_file(path, "projectspec", 0)? {
        return Ok(Some(project));
    }
    let ticlang = path.join("ticlang");
    if ticlang.is_dir() {
        if let Some(project) = find_project_file(&ticlang, "projectspec", 3)? {
            return Ok(Some(project));
        }
    }
    find_project_file(path, "projectspec", 3)
}

fn inspect_ccs(path: &Path) -> Result<ProjectInspection, String> {
    let root = if path.is_dir() {
        path
    } else {
        path.parent().ok_or("无法确定 CCS 工程目录")?
    };
    let cproject_path = root.join(".cproject");
    if !cproject_path.is_file() {
        return inspect_projectspec(path);
    }
    let cproject_text = fs::read_to_string(&cproject_path)
        .map_err(|error| format!("无法读取 .cproject：{error}"))?;
    let cproject = Element::parse(cproject_text.as_bytes())
        .map_err(|error| format!(".cproject 无法解析：{error}"))?;
    let mut defines = Vec::new();
    let mut include_paths = Vec::new();
    collect_ccs_options(&cproject, &mut defines, &mut include_paths);
    dedup(&mut defines);
    dedup(&mut include_paths);

    let name = fs::read_to_string(root.join(".project"))
        .ok()
        .and_then(|text| Element::parse(text.as_bytes()).ok())
        .and_then(|project| {
            find_element(&project, "name")
                .and_then(Element::get_text)
                .map(|value| value.into_owned())
        })
        .unwrap_or_else(|| file_name(root));
    let device = find_device(&cproject_text).ok_or("无法从 CCS 工程识别 MSPM0 芯片")?;
    let excluded_sources = ccs_source_exclusions(&cproject);
    let mut files = Vec::new();
    collect_local_sources(root, root, &excluded_sources, &mut files)?;
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let mut warnings = files
        .iter()
        .filter(|file| is_mspm0_startup(&source_basename(&file.path)))
        .map(|file| {
            format!(
                "{} 是 CCS 启动文件，转换时将替换为目标工具链版本",
                file.path
            )
        })
        .collect::<Vec<_>>();
    let requires_sysconfig = files.iter().any(|file| file.file_type == "syscfg")
        || files.iter().any(|file| {
            matches!(file.file_type.as_str(), "source" | "header")
                && fs::read_to_string(root.join(&file.path))
                    .is_ok_and(|content| content.contains("ti_msp_dl_config.h"))
        });
    if requires_sysconfig
        && (find_generated_sysconfig_file(root, "ti_msp_dl_config.c")?.is_none()
            || find_generated_sysconfig_file(root, "ti_msp_dl_config.h")?.is_none())
    {
        warnings.push(
            "工程使用 SysConfig，但缺少 ti_msp_dl_config.c/h；如果本机没有 CCS，请让发送方先构建一次并一并发送生成文件，或在本机配置 SysConfig/CCS 后再转换"
                .into(),
        );
    }
    Ok(ProjectInspection {
        kind: ProjectKind::Ccs,
        target_kind: ProjectKind::Keil,
        name,
        device,
        files,
        include_paths,
        defines,
        warnings,
    })
}

fn inspect_keil(_path: &Path) -> Result<ProjectInspection, String> {
    let uvprojx = if _path.is_file() {
        _path.to_path_buf()
    } else {
        find_project_file(_path, "uvprojx", 3)?.ok_or("Keil 工程中未找到 .uvprojx")?
    };
    let text =
        fs::read_to_string(&uvprojx).map_err(|error| format!("无法读取 Keil 工程：{error}"))?;
    let xml =
        Element::parse(text.as_bytes()).map_err(|error| format!(".uvprojx 无法解析：{error}"))?;
    let targets = collect_target_elements(&xml);
    let target = targets.first().copied().unwrap_or(&xml);
    let compiler = find_element(target, "Cads").unwrap_or(target);
    let name = find_element(target, "TargetName")
        .and_then(Element::get_text)
        .map(|value| value.into_owned())
        .unwrap_or_else(|| file_name(&uvprojx));
    let device = find_element(target, "Device")
        .and_then(Element::get_text)
        .map(|value| value.into_owned())
        .or_else(|| find_device(&text))
        .ok_or("无法从 Keil 工程识别 MSPM0 芯片")?;
    let mut defines = split_list(element_text(compiler, "Define").as_deref());
    let mut include_paths = split_list(element_text(compiler, "IncludePath").as_deref());
    dedup(&mut defines);
    dedup(&mut include_paths);
    let selected_root = if _path.is_dir() {
        _path
    } else {
        uvprojx.parent().unwrap_or(Path::new("."))
    };
    // TargetName / Device / Define / IncludePath 上面都是用 find_element 取的，深度优先
    // 只拿第一个 <Target>。但文件清单原先从根节点递归收集，会命中**每一个** Target 下的
    // <Groups>——Bootloader + App 这类多 Target 工程，两套源码会被压进同一个 CCS 工程，
    // 链接报重复符号，而且全程没有任何提示。这里把收集范围收窄到同一个 Target。
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    match targets.first() {
        Some(target) => collect_keil_groups(target, &uvprojx, selected_root, &mut files),
        // 没有 <Target> 节点的畸形工程：退回原来的全树扫描，至少别把文件全丢了。
        None => collect_keil_groups(&xml, &uvprojx, selected_root, &mut files),
    }
    if targets.len() > 1 {
        let names: Vec<String> = targets
            .iter()
            .map(|target| child_text(target, "TargetName").unwrap_or_else(|| "(未命名)".into()))
            .collect();
        warnings.push(format!(
            "该 Keil 工程有 {} 个 Target（{}），只转换第一个「{name}」；其余 Target 的源文件和配置不会带过来",
            targets.len(),
            preview_list(&names),
        ));
    }
    // `.uvprojx` 的 <Groups> 里几乎只列 .c/.s，头文件通常一个都不列——Keil 靠 IncludePath
    // 找它们。而 copy_project_sources 只复制清单里的条目，于是转出来的 CCS 工程里一个
    // 头文件都没有，导入后满屏 "could not open source file"，转换本身却报「成功」。
    // CCS 方向的 collect_local_sources 一直是全目录遍历，这里把两个方向对齐。
    let headers = collect_keil_headers(selected_root, &files, "")?;
    files.extend(headers);
    let project_dir = uvprojx.parent().unwrap_or(selected_root);
    let allowed_root = project_dir.parent().unwrap_or(project_dir);
    let canonical_project_dir = project_dir.canonicalize().ok();
    let canonical_allowed_root = allowed_root.canonicalize().ok();
    for include_path in &include_paths {
        let candidate = Path::new(include_path.trim());
        if candidate.as_os_str().is_empty()
            || candidate.is_absolute()
            || include_path.contains(['$', '%'])
        {
            continue;
        }
        let (Some(project_dir), Some(allowed_root), Ok(header_root)) = (
            canonical_project_dir.as_deref(),
            canonical_allowed_root.as_deref(),
            project_dir.join(candidate).canonicalize(),
        ) else {
            continue;
        };
        if !header_root.is_dir() || !header_root.starts_with(allowed_root) {
            continue;
        }
        let prefix = if let Ok(relative) = header_root.strip_prefix(project_dir) {
            relative.to_string_lossy().replace('\\', "/")
        } else {
            format!(
                "../{}",
                header_root
                    .strip_prefix(allowed_root)
                    .unwrap_or(&header_root)
                    .to_string_lossy()
                    .replace('\\', "/")
            )
        };
        let prefix = (!prefix.is_empty()).then(|| format!("{}/", prefix.trim_end_matches('/')));
        let headers = collect_keil_headers(&header_root, &files, prefix.as_deref().unwrap_or(""))?;
        files.extend(headers);
    }
    // 工程目录之外的 include 目录（`..\common\inc` 这类共享代码）不会被复制进输出，
    // generate_ccs 也只会为已复制文件的父目录生成 -I，所以这些目录在转换后必然丢失。
    // SDK 自己的 include 由模板负责，不在此列，但两者从路径上分不开，提示里说明一下。
    let escaping = escaping_include_paths(project_dir, allowed_root, &include_paths);
    if !escaping.is_empty() {
        warnings.push(format!(
            "以下 include 目录在工程目录之外，未随工程复制，转换后可能需要在 CCS 中手动补充（属于 MSPM0 SDK 的可忽略）：{}",
            preview_list(&escaping)
        ));
    }
    if let Some(libraries) = element_text(&xml, "Misc") {
        if libraries.contains(".a") {
            warnings
                .push("Keil 预编译库不会直接用于 CCS，将尝试从 SDK 选择 TI Clang 对应库".into());
        }
    }
    Ok(ProjectInspection {
        kind: ProjectKind::Keil,
        target_kind: ProjectKind::Ccs,
        name,
        device,
        files,
        include_paths,
        defines,
        warnings,
    })
}

/// 挑出落在工程目录之外的 include 目录。
///
/// 先按路径成分识别绝对路径和 `..`，再用真实路径判断它是否已落在允许复制的一层父目录内。
/// Keil 的 `$PROJ_DIR$` 这类变量按普通目录名处理，不会误报。
fn escaping_include_paths(
    root: &Path,
    allowed_root: &Path,
    include_paths: &[String],
) -> Vec<String> {
    let mut escaping = Vec::new();
    for raw in include_paths {
        let value = raw.trim();
        if value.is_empty() {
            continue;
        }
        let candidate = Path::new(value);
        let mut depth = 0i32;
        let mut outside = false;
        for component in candidate.components() {
            match component {
                Component::Prefix(_) | Component::RootDir => {
                    outside = true;
                    break;
                }
                Component::ParentDir => {
                    depth -= 1;
                    if depth < 0 {
                        outside = true;
                        break;
                    }
                }
                Component::CurDir => {}
                Component::Normal(_) => depth += 1,
            }
        }
        if !outside {
            continue;
        }
        // 已被复制范围覆盖的路径不算逃逸；相对路径必须从工程目录解析。
        let resolved = if candidate.is_absolute() {
            candidate.canonicalize()
        } else {
            root.join(candidate).canonicalize()
        };
        if let (Ok(resolved), Ok(allowed_root)) = (resolved, allowed_root.canonicalize()) {
            if resolved.starts_with(&allowed_root) {
                continue;
            }
        }
        escaping.push(value.to_string());
    }
    dedup(&mut escaping);
    escaping
}

/// 扫工程目录收头文件，补上 `.uvprojx` 的 `<Groups>` 不列头文件造成的缺口。
///
/// 只收 `source_type` 认成 `header` 的扩展名，且跳过已经在清单里的路径（Group 里偶尔
/// 确实会列几个 .h）。跳过的目录与 CCS 方向的 [`collect_local_sources`] 保持一致：
/// 构建产物目录里的头文件是上一次编译留下的副本，收进来只会和源码打架。
fn collect_keil_headers(
    root: &Path,
    existing: &[ProjectFile],
    path_prefix: &str,
) -> Result<Vec<ProjectFile>, String> {
    fn visit(
        root: &Path,
        current: &Path,
        path_prefix: &str,
        taken: &mut BTreeSet<String>,
        found: &mut Vec<ProjectFile>,
    ) -> Result<(), String> {
        // 读不动的子目录（权限、被占用）不该让整次解析失败：跳过它继续走。
        let Ok(entries) = fs::read_dir(current) else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if should_descend(&entry, &file_type, LinkPolicy::Follow) {
                if !SKIPPED_DIRECTORIES.contains(&entry.file_name().to_string_lossy().as_ref()) {
                    visit(root, &path, path_prefix, taken, found)?;
                }
                continue;
            }
            if source_type(&path) != Some("header") {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let relative = format!("{path_prefix}{relative}");
            // Windows 路径不区分大小写，去重也得跟着不区分，否则同一个头文件会被
            // 收两次、在 CCS 工程里生成两个 <file> 节点。
            if !taken.insert(relative.to_ascii_lowercase()) {
                continue;
            }
            found.push(ProjectFile {
                path: relative,
                group: source_group("header").into(),
                file_type: "header".into(),
                // 头文件不参与构建，excluded 对它没有意义。
                excluded: false,
            });
        }
        Ok(())
    }

    let mut taken: BTreeSet<String> = existing
        .iter()
        .map(|file| file.path.replace('\\', "/").to_ascii_lowercase())
        .collect();
    let mut found = Vec::new();
    visit(root, root, path_prefix, &mut taken, &mut found)?;
    // 目录遍历顺序在不同文件系统上不保证一致，排序让转换结果可复现。
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// 按文档顺序收集 `.uvprojx` 里所有的 `<Target>` 节点。
///
/// 用来判断工程是不是多 Target，以及把文件收集限制在第一个 Target 内——
/// 其余字段（TargetName / Device / Define / IncludePath）本来就只取第一个。
fn collect_target_elements(element: &Element) -> Vec<&Element> {
    fn visit<'a>(element: &'a Element, found: &mut Vec<&'a Element>) {
        if element.name == "Target" {
            found.push(element);
            // Target 不会嵌套 Target，命中之后不必再往下走。
            return;
        }
        for child in &element.children {
            if let XMLNode::Element(child) = child {
                visit(child, found);
            }
        }
    }
    let mut found = Vec::new();
    visit(element, &mut found);
    found
}

/// 读 `<File>` / `<Group>` 上的 `<IncludeInBuild>` 标记。
///
/// Keil 把它埋在 `FileOption`/`GroupOption` → `CommonProperty` 下面，只有被用户显式
/// 改过的条目才会写出来，所以「没有这个节点」= 参与构建，用 `None` 表示、由调用方
/// 决定回退到什么默认值。取值 `0` 为排除，其余（通常是 `1`）为参与。
///
/// 只在当前节点的 Option 子树里找，不能用全树搜索：`<Group>` 下面就是各个 `<File>`，
/// 全树搜会把某个文件的标记当成整个 Group 的。
fn keil_include_in_build(element: &Element) -> Option<bool> {
    let option = element
        .get_child("FileOption")
        .or_else(|| element.get_child("GroupOption"))?;
    let common = option.get_child("CommonProperty")?;
    let value = child_text(common, "IncludeInBuild")?;
    Some(value.trim() != "0")
}

fn collect_keil_groups(
    element: &Element,
    uvprojx: &Path,
    selected_root: &Path,
    files: &mut Vec<ProjectFile>,
) {
    if element.name == "Group" {
        let group = child_text(element, "GroupName").unwrap_or_else(|| "Source".into());
        // 整个 Group 被排除时，Keil 把 <IncludeInBuild>0 写在 GroupOption 下面，
        // 组里的文件各自不再重复标注，所以要先取出来当作默认值。
        let group_excluded = keil_include_in_build(element) == Some(false);
        if let Some(file_list) = element.get_child("Files") {
            for child in &file_list.children {
                let XMLNode::Element(file) = child else {
                    continue;
                };
                if file.name != "File" {
                    continue;
                }
                let Some(raw_path) = child_text(file, "FilePath") else {
                    continue;
                };
                let resolved = uvprojx.parent().unwrap_or(Path::new(".")).join(&raw_path);
                let Some(kind) = source_type(&resolved) else {
                    continue;
                };
                let display = resolved
                    .canonicalize()
                    .ok()
                    .and_then(|path| {
                        path.strip_prefix(selected_root.canonicalize().ok()?)
                            .ok()
                            .map(Path::to_path_buf)
                    })
                    .unwrap_or_else(|| PathBuf::from(&raw_path))
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push(ProjectFile {
                    path: display,
                    group: group.clone(),
                    file_type: kind.into(),
                    // 文件自己的标注优先于所在 Group 的默认值。
                    excluded: keil_include_in_build(file)
                        .map(|included| !included)
                        .unwrap_or(group_excluded),
                });
            }
        }
        return;
    }
    for child in &element.children {
        if let XMLNode::Element(child) = child {
            collect_keil_groups(child, uvprojx, selected_root, files);
        }
    }
}

fn inspect_projectspec(path: &Path) -> Result<ProjectInspection, String> {
    let projectspec = if path.is_file() {
        path.to_path_buf()
    } else {
        find_ccs_projectspec(path)?.ok_or("CCS 工程中未找到 .projectspec")?
    };
    let text = fs::read_to_string(&projectspec).map_err(|error| error.to_string())?;
    let xml = Element::parse(text.as_bytes()).map_err(|error| error.to_string())?;
    let project = find_element(&xml, "project").ok_or(".projectspec 缺少 project 节点")?;
    let device = project
        .attributes
        .get("device")
        .cloned()
        .ok_or(".projectspec 缺少器件")?;
    let name = project
        .attributes
        .get("name")
        .cloned()
        .unwrap_or_else(|| file_name(&projectspec));
    let mut files = Vec::new();
    collect_projectspec_files(project, &projectspec, &mut files);
    Ok(ProjectInspection {
        kind: ProjectKind::Ccs,
        target_kind: ProjectKind::Keil,
        name,
        device,
        files,
        include_paths: Vec::new(),
        defines: Vec::new(),
        warnings: Vec::new(),
    })
}

fn collect_ccs_options(
    element: &Element,
    defines: &mut Vec<String>,
    include_paths: &mut Vec<String>,
) {
    if element.name == "option" {
        let class = element
            .attributes
            .get("superClass")
            .map(String::as_str)
            .unwrap_or("");
        let target = if class.contains("DEFINE") {
            Some(&mut *defines)
        } else if class.contains("INCLUDE_PATH") {
            Some(&mut *include_paths)
        } else {
            None
        };
        if let Some(target) = target {
            collect_attribute(element, "listOptionValue", "value", target);
        }
    }
    for child in &element.children {
        if let XMLNode::Element(child) = child {
            collect_ccs_options(child, defines, include_paths);
        }
    }
}

fn collect_local_sources(
    root: &Path,
    current: &Path,
    excluded_sources: &[String],
    files: &mut Vec<ProjectFile>,
) -> Result<(), String> {
    for entry in fs::read_dir(current).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        let relative = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(&entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        if should_descend(&entry, &file_type, LinkPolicy::Follow) {
            if !SKIPPED_DIRECTORIES.contains(&entry.file_name().to_string_lossy().as_ref()) {
                collect_local_sources(root, &entry.path(), excluded_sources, files)?;
            }
            continue;
        }
        let Some(kind) = source_type(&entry.path()) else {
            continue;
        };
        if kind != "header" && is_ccs_source_excluded(&relative, excluded_sources) {
            continue;
        }
        files.push(ProjectFile {
            path: relative,
            group: source_group(kind).into(),
            file_type: kind.into(),
            // CCS 方向对被排除的源文件是直接不收（上面那个 continue），走到这里的
            // 一定参与构建。和 Keil 方向「复制但标记」的处理不同，但两者都能避免
            // 互斥实现同时进构建。
            excluded: false,
        });
    }
    Ok(())
}

fn ccs_source_exclusions(cproject: &Element) -> Vec<String> {
    let mut exclusions = Vec::new();
    let Some(source_entries) = find_element(cproject, "sourceEntries") else {
        return exclusions;
    };
    for child in &source_entries.children {
        let XMLNode::Element(entry) = child else {
            continue;
        };
        let base = normalize_ccs_source_path(
            entry
                .attributes
                .get("name")
                .map(String::as_str)
                .unwrap_or(""),
        );
        for excluded in entry
            .attributes
            .get("excluding")
            .map(String::as_str)
            .unwrap_or("")
            .split('|')
        {
            let excluded = normalize_ccs_source_path(excluded);
            if excluded.is_empty() {
                continue;
            }
            if base.is_empty() || excluded == base || excluded.starts_with(&format!("{base}/")) {
                exclusions.push(excluded);
            } else {
                exclusions.push(format!("{base}/{excluded}"));
            }
        }
    }
    dedup(&mut exclusions);
    exclusions
}

fn normalize_ccs_source_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn is_ccs_source_excluded(path: &str, exclusions: &[String]) -> bool {
    let path = normalize_ccs_source_path(path);
    exclusions.iter().any(|excluded| {
        path == *excluded
            || path
                .strip_prefix(excluded)
                .is_some_and(|suffix| suffix.starts_with('/'))
    })
}

fn collect_projectspec_files(project: &Element, projectspec: &Path, files: &mut Vec<ProjectFile>) {
    for child in &project.children {
        let XMLNode::Element(element) = child else {
            continue;
        };
        if element.name != "file" {
            continue;
        }
        let Some(path) = element.attributes.get("path") else {
            continue;
        };
        let resolved = projectspec.parent().unwrap_or(Path::new(".")).join(path);
        let Some(kind) = source_type(&resolved) else {
            continue;
        };
        files.push(ProjectFile {
            path: path.replace('\\', "/"),
            group: source_group(kind).into(),
            file_type: kind.into(),
            // .projectspec 用 excludeFromBuild="true" 表达同一件事，缺省为参与构建。
            excluded: element
                .attributes
                .get("excludeFromBuild")
                .is_some_and(|value| value.eq_ignore_ascii_case("true")),
        });
    }
}

fn source_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "c" | "cc" | "cpp" | "cxx" | "s" | "asm" => Some("source"),
        "h" | "hpp" => Some("header"),
        "syscfg" => Some("syscfg"),
        _ => None,
    }
}

fn source_group(kind: &str) -> &'static str {
    match kind {
        "header" => "Headers",
        "syscfg" => "SysConfig",
        _ => "Source",
    }
}

/// 从工程文件的原始文本里找器件号。
///
/// 原先只看**第一处** `MSPM0`：`take_while` 遇到非字母数字（比如 `_`）就停，凑不满
/// 长度就返回 None，不会再往后找。而 `.cproject` 里 `${COM_TI_MSPM0_SDK_INSTALL_DIR}`
/// 这种宏很可能排在真正的器件号前面——于是一个明明写着 MSPM0G3507 的工程会被
/// 判成「无法识别 MSPM0 芯片」而拒绝转换。改成遍历所有出现位置，取第一个像器件号的。
fn find_device(text: &str) -> Option<String> {
    // 先认明确表达「这是器件」的那几个键。两代 CCS 的 .cproject 里都有
    // `DEVICE_CONFIGURATION_ID=Cortex M.MSPM0G3507`；CCS 12 的 .ccsproject 另有
    // `deviceVariant value="Cortex M.MSPM0G3507"`（CCS 21/Theia 已经不写这个字段了）。
    //
    // 兜底的全文扫描能work只是因为这些键恰好排在 ${COM_TI_MSPM0_SDK_INSTALL_DIR}
    // 前面——那是文件生成顺序的巧合，不是可以依赖的性质。有明确来源就别赌顺序。
    for key in ["DEVICE_CONFIGURATION_ID", "deviceVariant"] {
        if let Some(device) = text
            .match_indices(key)
            .filter_map(|(start, _)| first_device_token(&text[start..]))
            .next()
        {
            return Some(device);
        }
    }
    first_device_token(text)
}

/// 从一段文本里取第一个形如 `MSPM0G3507` 的器件号。
///
/// 长度必须超过 `MSPM0` 本身，否则 `${COM_TI_MSPM0_SDK_INSTALL_DIR}` 里那个
/// 紧跟下划线的 `MSPM0` 会被当成器件号。
fn first_device_token(text: &str) -> Option<String> {
    text.match_indices("MSPM0").find_map(|(start, _)| {
        let device: String = text[start..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric())
            .collect();
        (device.len() > 5).then_some(device)
    })
}

fn file_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .and_then(|value| value.to_str())
        .unwrap_or("project")
        .to_string()
}

fn dedup(values: &mut Vec<String>) {
    values.sort();
    values.dedup();
}

pub fn validate_resources(sdk_path: &Path, pack_path: &Path) -> Result<ResourceInfo, String> {
    let sdk_version = validate_sdk(sdk_path)?;
    let (pack_name, pack_version, devices) = validate_pack(pack_path)?;
    Ok(ResourceInfo {
        sdk_version,
        pack_name,
        pack_version,
        devices,
    })
}

fn validate_pack(pack_path: &Path) -> Result<(String, String, Vec<String>), String> {
    let pdsc = Element::parse(read_pdsc(pack_path)?.as_bytes())
        .map_err(|error| format!("Pack PDSC 无法解析：{error}"))?;
    let pack_name = child_text(&pdsc, "name").ok_or("Pack PDSC 缺少名称")?;
    let pack_version = find_element(&pdsc, "release")
        .and_then(|element| element.attributes.get("version"))
        .cloned()
        .ok_or("Pack PDSC 缺少版本号")?;
    let mut devices = Vec::new();
    collect_attribute(&pdsc, "device", "Dname", &mut devices);
    devices.sort();
    devices.dedup();
    if devices.is_empty() {
        return Err("Pack PDSC 未声明任何器件".into());
    }
    Ok((pack_name, pack_version, devices))
}

fn validate_sdk(sdk_path: &Path) -> Result<String, String> {
    let product_path = sdk_path.join(".metadata/product.json");
    let product: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&product_path)
            .map_err(|_| format!("SDK 无效：未找到 {}", product_path.display()))?,
    )
    .map_err(|error| format!("SDK product.json 无法解析：{error}"))?;
    if product.get("name").and_then(|value| value.as_str()) != Some("mspm0_sdk") {
        return Err("所选目录不是 MSPM0 SDK".into());
    }
    Ok(product
        .get("version")
        .and_then(|value| value.as_str())
        .ok_or("SDK product.json 缺少版本号")?
        .to_string())
}

fn read_pdsc(pack_path: &Path) -> Result<String, String> {
    if pack_path.is_dir() {
        let path = find_first_file(pack_path, "pdsc")?.ok_or("Pack 目录中未找到 .pdsc")?;
        return fs::read_to_string(&path)
            .map_err(|error| format!("无法读取 {}：{error}", path.display()));
    }
    if !pack_path.is_file() {
        return Err("Pack 文件或目录不存在".into());
    }
    if pack_path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("pdsc"))
    {
        return fs::read_to_string(pack_path)
            .map_err(|error| format!("无法读取 {}：{error}", pack_path.display()));
    }
    let file = File::open(pack_path).map_err(|error| format!("无法打开 Pack：{error}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("Pack 不是有效压缩包：{error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
        if entry.name().to_ascii_lowercase().ends_with(".pdsc") {
            let mut content = String::new();
            entry
                .read_to_string(&mut content)
                .map_err(|error| format!("无法读取 Pack PDSC：{error}"))?;
            return Ok(content);
        }
    }
    Err("Pack 中未找到 .pdsc".into())
}

pub fn detect_project(path: &Path) -> Result<ProjectKind, String> {
    if path.is_file() {
        return match path.extension().and_then(|value| value.to_str()) {
            Some("uvprojx") => Ok(ProjectKind::Keil),
            Some("projectspec") => Ok(ProjectKind::Ccs),
            _ => Err("请选择 CCS/Keil 工程目录或工程文件".into()),
        };
    }

    if !path.is_dir() {
        return Err("工程路径不存在".into());
    }
    if path.join(".cproject").is_file() {
        return Ok(ProjectKind::Ccs);
    }
    let ccs = find_project_file(path, "projectspec", 3)?.is_some();
    let keil = find_project_file(path, "uvprojx", 3)?.is_some();
    match (ccs, keil) {
        (true, false) => return Ok(ProjectKind::Ccs),
        (false, true) => return Ok(ProjectKind::Keil),
        (true, true) => {
            return Err(
                "目录中同时存在 CCS 和 Keil 工程，请手动选择转换方向或更具体的工程子目录".into(),
            )
        }
        (false, false) => {}
    }
    Err("未找到 CCS 的 .cproject/.projectspec 或 Keil 的 .uvprojx".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 测试用的临时目录守卫：断言失败提前 panic 时也会把目录带走。
    ///
    /// 各条测试末尾的 `fs::remove_dir_all(root).unwrap()` 只在**全部断言都通过**时才
    /// 执行——一旦中途 panic 就跳过了，于是 %TEMP% 里长期堆着一串 ti-toolbox-*。
    /// 单个目录只有几十 KB，但攒起来碍眼，而且被跳过的恰恰是失败那次留下的现场，
    /// 想看反而不知道是哪个。用 Drop 兜住，退出路径就只有一条了。
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("ti-toolbox-{name}-{}", temp_id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    // 让它能直接传给 fs::read_dir / Path::join 这类接受 AsRef<Path> 的 API，
    // 调用点就不用到处写 .path()。
    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 造一棵最小的合成 SDK，只包含 `convert_project` 真正会读的那几个文件。
    ///
    /// 真实 SDK 有 2 GB，不可能入库，于是 Keil→CCS 这条主链路——
    /// `ensure_output_available` / `staging_path` / `ScopedDir` / `copy_project_sources`
    /// / `generate_ccs` / 改名交付——在 CI 里一行都没被执行过。合成 SDK 让这条链路
    /// 可以在几毫秒内跑完整遍，代价只是一个 .projectspec 模板。
    fn synthetic_sdk(root: &Path, device: &str) -> PathBuf {
        let sdk = root.join("mspm0_sdk_synthetic");
        fs::create_dir_all(sdk.join(".metadata")).unwrap();
        fs::write(
            sdk.join(".metadata/product.json"),
            r#"{"name":"mspm0_sdk","version":"2.10.00.04"}"#,
        )
        .unwrap();
        // generate_ccs 从 <template_root>/ticlang 下找唯一的 .projectspec 当模板。
        let template = sdk
            .join("examples/nortos")
            .join(format!("LP_{device}"))
            .join("driverlib/empty/ticlang");
        fs::create_dir_all(&template).unwrap();
        fs::write(
            template.join("empty_LP_MSPM0G3507_nortos_ticlang.projectspec"),
            r#"<projectSpec><project title="empty" name="empty" device="MSPM0G3507" compilerBuildOptions="-mcpu=cortex-m0plus"><file path="main.c" openOnCreate="true"/></project></projectSpec>"#,
        )
        .unwrap();
        sdk
    }

    /// 造一个最小的 Keil 工程：一个 .uvprojx、一个被 Group 列出的 .c，
    /// 外加一个只存在于磁盘上、Group 里不列的头文件。
    fn synthetic_keil_project(root: &Path) -> PathBuf {
        let project = root.join("keil_project");
        fs::create_dir_all(project.join("inc")).unwrap();
        fs::write(
            project.join("main.c"),
            "#include \"app.h\"\nint main(void) { return 0; }\n",
        )
        .unwrap();
        fs::write(project.join("inc/app.h"), "#pragma once\n").unwrap();
        fs::write(
            project.join("Blinky.uvprojx"),
            r#"<Project><Targets><Target><TargetName>Blinky</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption><TargetArmAds><Cads><VariousControls><Define>APP_DEBUG</Define><IncludePath>.;inc</IncludePath></VariousControls></Cads></TargetArmAds></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
        )
        .unwrap();
        project
    }

    /// 端到端转换测试需要真实的 MSPM0 SDK（约 2 GB）、DFP pack 和样例工程。
    /// 这些体积过大不适合入库，所以相关测试标了 `#[ignore]`，路径改由环境变量提供。
    ///
    /// 只需要覆盖转换主链路时用 [`synthetic_sdk`]，那条不带 `#[ignore]`、CI 会跑。
    /// 本地运行方式见 CONTRIBUTING.md「端到端测试」一节。
    fn fixture(var: &str) -> String {
        match std::env::var(var) {
            Ok(value) if !value.trim().is_empty() => value,
            _ => panic!(
                "端到端测试需要环境变量 {var}，请先设置后再用 \
                 `cargo test -p ti-toolbox-core -- --ignored` 运行（详见 CONTRIBUTING.md）"
            ),
        }
    }

    /// 这个判定直接决定「构建通过 / 失败」，而它读的是 CCS 的自由格式日志。
    /// 硬匹配 `0 out of 1` 曾经把带引用工程的干净构建判成失败，所以把形状钉死在这里。
    #[test]
    fn reads_the_ccs_project_error_count_for_any_total() {
        for log in [
            "0 out of 1 projects have errors",
            "0 out of 3 projects have errors",
            "**** Build Finished ****\n0 out of 12 projects have errors\n",
            "[14:02:11] 0 out of 2 projects have errors",
            "0 out of 1 projects have errors\r\n",
        ] {
            assert!(ccs_reported_no_errors(log), "{log:?} 应当判为无错误");
        }

        for log in [
            "1 out of 1 projects have errors",
            "2 out of 3 projects have errors",
            // 前面那个计数必须是完整的一段，不能是别的数字的结尾。
            "10 out of 12 projects have errors",
            // 总数得是数字，避免把别的句子读成结论。
            "0 out of some projects have errors",
            "0 out of 1 projects have warnings",
            // 日志里根本没有这一行时保持保守：不认为构建成功。
            "**** Build Finished ****",
            "",
        ] {
            assert!(!ccs_reported_no_errors(log), "{log:?} 不应当判为无错误");
        }
    }

    /// 回归：判定曾经扫的是 `clean.log` 和 `full.log` 拼起来的整份日志。
    /// clean 步骤自己会打印一行 `0 out of N projects have errors`，于是 any() 永远命中，
    /// full build 里真正的错误汇总被完全盖住——这条检查等于没有。
    #[test]
    fn judges_the_ccs_build_from_the_full_build_log_alone() {
        let clean_log = "**** Clean-only build ****\n0 out of 1 projects have errors\n";
        let failing_full_log = "**** Build of configuration Debug ****\n\
             ../main.c:12:3: error: 'foo' undeclared\n\
             1 out of 1 projects have errors\n";

        // 前提：拼接后的日志确实会被误判为「无错误」，这正是当初的 bug。
        let concatenated = format!("{clean_log}\n{failing_full_log}");
        assert!(
            ccs_reported_no_errors(&concatenated),
            "拼接日志里 clean 的汇总行会命中，所以绝不能拿它做判定"
        );

        // clean 通过、full 失败 → 整体必须判失败。
        assert!(!ccs_normal_build_succeeded(true, true, failing_full_log));
        // 两步都通过且 full 报告 0 错误 → 才算通过。
        assert!(ccs_normal_build_succeeded(
            true,
            true,
            "0 out of 1 projects have errors\n"
        ));
        // eclipsec 退出码非 0 时，日志说什么都不作数。
        assert!(!ccs_normal_build_succeeded(
            true,
            false,
            "0 out of 1 projects have errors\n"
        ));
        assert!(!ccs_normal_build_succeeded(
            false,
            true,
            "0 out of 1 projects have errors\n"
        ));
        // clean 步骤是否打印汇总行没有验证过，所以不对它做这个要求。
        assert!(ccs_normal_build_succeeded(
            true,
            true,
            "0 out of 2 projects have errors\n"
        ));
    }

    /// UV4 的早退型失败（工程打不开、缺 DFP、许可证不可用）不会写出 target 汇总行，
    /// 原先这条路径返回 `Err("等待 Keil 构建日志超时")`，把退出码和已读日志一起丢掉。
    #[test]
    fn explains_why_the_keil_build_failed_instead_of_reporting_a_timeout() {
        let no_summary = "*** error 15: cannot open project file\n";

        // 缺 DFP / 打不开工程这一档要给出可操作的提示，而不是「构建失败」四个字。
        let missing_pack = keil_failure_summary(false, Some(15), no_summary);
        assert!(missing_pack.contains("15"), "{missing_pack}");
        assert!(missing_pack.contains("DFP"), "{missing_pack}");

        // 普通编译错误另有一档，别和上面那条混在一起。
        let compile_error = keil_failure_summary(false, Some(2), "app.c(3): error: ...\n");
        assert!(compile_error.contains('2'), "{compile_error}");
        assert!(!compile_error.contains("DFP"), "{compile_error}");

        // 卡死被主动终止时，summary 要说清是超时而不是编译错误。
        let hung = keil_failure_summary(true, None, "");
        assert!(hung.contains("无响应"), "{hung}");

        // 退出码正常却没有汇总行，以及被外部信号杀掉，都要有各自的说法。
        assert!(keil_failure_summary(false, Some(0), "").contains("汇总行"));
        assert!(keil_failure_summary(false, None, "").contains("终止"));

        // 日志说 0 错误但退出码 >= 2：两边矛盾时如实说出来，不能判成通过。
        let contradictory =
            keil_failure_summary(false, Some(11), "demo - 0 Error(s), 0 Warning(s)");
        assert!(contradictory.contains("11"), "{contradictory}");
    }

    #[test]
    fn detects_ccs_and_keil_projects_from_a_directory() {
        let ccs = TempDir::new("ccs");
        fs::write(ccs.join(".cproject"), "<cproject/>").unwrap();
        assert_eq!(detect_project(&ccs).unwrap(), ProjectKind::Ccs);

        let keil = TempDir::new("keil");
        fs::create_dir_all(keil.join("keil")).unwrap();
        fs::write(keil.join("keil/demo.uvprojx"), "<Project/>").unwrap();
        assert_eq!(detect_project(&keil).unwrap(), ProjectKind::Keil);

        let mixed = TempDir::new("mixed");
        fs::create_dir_all(mixed.join("gcc")).unwrap();
        fs::create_dir_all(mixed.join("ticlang")).unwrap();
        fs::create_dir_all(mixed.join("keil")).unwrap();
        fs::write(
            mixed.join("gcc/demo_gcc.projectspec"),
            r#"<projectSpec><project name="gcc" device="MSPM0G3507" toolChain="GNU"/></projectSpec>"#,
        )
        .unwrap();
        fs::write(
            mixed.join("ticlang/demo_ticlang.projectspec"),
            r#"<projectSpec><project name="ticlang" device="MSPM0G3507" toolChain="TICLANG"/></projectSpec>"#,
        )
        .unwrap();
        fs::write(
            mixed.join("keil/demo.uvprojx"),
            r#"<Project><Targets><Target><TargetName>keil</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption></Target></Targets></Project>"#,
        )
        .unwrap();
        assert!(detect_project(&mixed).is_err());

        let ccs = inspect_project_as(&mixed, Some(ProjectKind::Ccs)).unwrap();
        assert_eq!(ccs.kind, ProjectKind::Ccs);
        assert_eq!(ccs.name, "ticlang");

        let keil = inspect_project_as(&mixed, Some(ProjectKind::Keil)).unwrap();
        assert_eq!(keil.kind, ProjectKind::Keil);
        assert_eq!(keil.name, "keil");
    }

    #[test]
    fn validates_user_selected_sdk_and_pack() {
        let root = TempDir::new("resources");
        let sdk = root.join("sdk");
        fs::create_dir_all(sdk.join(".metadata")).unwrap();
        fs::write(
            sdk.join(".metadata/product.json"),
            r#"{"name":"mspm0_sdk","version":"2.10.00.04"}"#,
        )
        .unwrap();
        let pack = root.join("pack");
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("TexasInstruments.pdsc"),
            r#"<package><name>MSPM0_DFP</name><releases><release version="1.3.1"/></releases><devices><family><device Dname="MSPM0G3507"/></family></devices></package>"#,
        )
        .unwrap();

        let info = validate_resources(&sdk, &pack).unwrap();
        assert_eq!(info.sdk_version, "2.10.00.04");
        assert_eq!(info.pack_version, "1.3.1");
        assert_eq!(info.devices, ["MSPM0G3507"]);
    }

    #[test]
    fn discovers_an_installed_pack_for_the_project_device() {
        let root = TempDir::new("discover-environment");
        let project = root.join("project");
        let sdk = root.join("mspm0_sdk_2_10_00_04");
        let keil = root.join("Keil_v5");
        let pack = keil.join("ARM/Packs/TexasInstruments/MSPM0G1X0X_G3X0X_DFP/1.3.1");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(sdk.join(".metadata")).unwrap();
        fs::create_dir_all(keil.join("UV4")).unwrap();
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            project.join(".project"),
            "<projectDescription><name>demo</name></projectDescription>",
        )
        .unwrap();
        fs::write(project.join(".cproject"), r#"<cproject><option superClass="compiler.DEFINE"><listOptionValue value="__MSPM0G3507__"/></option></cproject>"#).unwrap();
        fs::write(project.join("main.c"), "int main(void) { return 0; }").unwrap();
        fs::write(
            sdk.join(".metadata/product.json"),
            r#"{"name":"mspm0_sdk","version":"2.10.00.04"}"#,
        )
        .unwrap();
        fs::write(keil.join("UV4/UV4.exe"), "fixture").unwrap();
        fs::write(
            pack.join("TexasInstruments.MSPM0G1X0X_G3X0X_DFP.pdsc"),
            r#"<package><vendor>TexasInstruments</vendor><name>MSPM0G1X0X_G3X0X_DFP</name><releases><release version="1.3.1"/></releases><devices><family><device Dname="MSPM0G3507"/></family></devices></package>"#,
        )
        .unwrap();
        fs::create_dir_all(keil.join("ARM/PACK/.Web")).unwrap();
        fs::write(
            keil.join("ARM/PACK/.Web/TexasInstruments.MSPM0G1X0X_G3X0X_DFP.pdsc"),
            r#"<package><vendor>TexasInstruments</vendor><name>MSPM0G1X0X_G3X0X_DFP</name><releases><release version="9.9.9"/></releases><devices><family><device Dname="MSPM0G3507"/></family></devices></package>"#,
        )
        .unwrap();

        let request = EnvironmentRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            ccs_path: String::new(),
            keil_path: keil.to_string_lossy().into_owned(),
            sysconfig_path: String::new(),
            search_depth: 2,
        };
        let found = discover_environment(&request).unwrap();

        assert_eq!(
            Path::new(found.pack_path.as_deref().unwrap())
                .canonicalize()
                .unwrap(),
            pack.canonicalize().unwrap()
        );
        assert!(found.pack_installed);
        assert_eq!(found.pack_name.as_deref(), Some("MSPM0G1X0X_G3X0X_DFP"));
        assert_eq!(found.pack_version.as_deref(), Some("1.3.1"));
        assert_eq!(
            found.pack_download_url.as_deref(),
            Some("https://www.keil.arm.com/packs/mspm0g1x0x_g3x0x_dfp-texasinstruments/boards/")
        );

        fs::remove_dir_all(keil.join("ARM/Packs/TexasInstruments")).unwrap();
        let catalog = discover_environment(&request).unwrap();
        assert!(!catalog.pack_installed);
        assert_eq!(catalog.pack_version.as_deref(), Some("9.9.9"));
    }

    #[test]
    fn discovers_keil_environment_without_a_project() {
        let root = TempDir::new("discover-keil-environment");
        let sdk = root.join("mspm0_sdk_2_10_00_04");
        let keil = root.join("Keil_v5");
        let sysconfig = root.join("sysconfig_1.26.2");
        fs::create_dir_all(sdk.join(".metadata")).unwrap();
        fs::create_dir_all(keil.join("UV4")).unwrap();
        fs::create_dir_all(&sysconfig).unwrap();
        fs::write(
            sdk.join(".metadata/product.json"),
            r#"{"name":"mspm0_sdk","version":"2.10.00.04"}"#,
        )
        .unwrap();
        fs::write(keil.join("UV4/UV4.exe"), "fixture").unwrap();
        fs::write(sysconfig.join("sysconfig_gui.bat"), "fixture").unwrap();
        fs::write(sysconfig.join("sysconfig_cli.bat"), "fixture").unwrap();

        let found = discover_keil_environment(&KeilEnvironmentRequest {
            sdk_path: sdk.to_string_lossy().into_owned(),
            keil_path: keil.to_string_lossy().into_owned(),
            sysconfig_path: sysconfig.to_string_lossy().into_owned(),
            search_depth: 2,
        })
        .unwrap();

        assert_eq!(found.sdk_version.as_deref(), Some("2.10.00.04"));
        assert!(found
            .keil_executable
            .as_deref()
            .is_some_and(|path| path.ends_with("UV4.exe")));
        assert!(found
            .sysconfig_executable
            .as_deref()
            .is_some_and(|path| path.ends_with("sysconfig_gui.bat")));
        assert!(found.warnings.is_empty());
    }

    #[test]
    fn keeps_existing_keil_tools_and_reuses_an_equivalent_sysconfig_entry() {
        let command = r#""D:\ti\ccs2100\sysconfig_1.26.2\sysconfig_gui.bat""#;
        let directory = r"D:\ti\sdk";
        let arguments = r##"--compiler keil -s ".metadata\product.json" "#E""##;
        let choose =
            |registry: &str| choose_keil_tool_slot(registry, command, directory, arguments);
        let registry = r##"
Mtx0    REG_SZ    User Tool
Mex0    REG_SZ    C:\tools\user.exe
Mtx1    REG_SZ    Sysconfig v1.26.2
Mex1    REG_SZ    "D:\ti\ccs2100\sysconfig_1.26.2\sysconfig_gui.bat"
Mid0    REG_SZ    D:\ti\sdk
Mag1    REG_SZ    --compiler keil -s ".metadata\product.json" "#E"
Mid1    REG_SZ    d:\TI\SDK
"##;
        assert_eq!(choose(registry), Some((1, true)));
        assert_eq!(
            choose(&registry.replace("Mid1", "Other1")),
            Some((2, false))
        );
        assert_eq!(choose(&registry.replace("keil", "gcc")), Some((2, false)));
        assert_eq!(choose(&registry.replace("SDK", "old")), Some((2, false)));
        assert_eq!(choose("MFG0    REG_DWORD    0x900"), Some((1, false)));
    }

    #[test]
    fn updates_own_keil_tools_entry_when_sdk_or_arguments_change() {
        let registry = r##"
Mtx3    REG_SZ    TI工具箱 SysConfig - SDK 2.10.00.04
Mex3    REG_SZ    "D:\ti\sysconfig_1.28.0\sysconfig_gui.bat"
Mid3    REG_SZ    D:\ti\sdk
Mag3    REG_SZ    --compiler keil -s ".metadata\product.json" "#E"
"##;
        let command = r#""D:\ti\sysconfig_1.28.0\sysconfig_gui.bat""#;
        let directory = r"D:\ti\sdk";
        let arguments = r##"--compiler keil -s ".metadata\product.json" "#E""##;
        let choose =
            |registry: &str| choose_keil_tool_slot(registry, command, directory, arguments);
        assert_eq!(choose(registry), Some((3, true)));
        assert_eq!(choose(&registry.replace("sdk", "old")), Some((3, false)));
        assert_eq!(choose(&registry.replace("#E", "#F")), Some((3, false)));
        assert_eq!(choose(&registry.replace("1.28", "1.26")), Some((3, false)));
    }

    #[test]
    fn updates_the_sdk_keil_sysconfig_files_with_selected_paths() {
        let bat = "@echo off\r\nset SYSCFG_PATH=old\\sysconfig_cli.bat\r\necho ready\r\n";
        let cfg = "[Old]\r\nCommand=old\r\nInitial Folder=old\r\nArguments=keep\r\n";
        let (updated_bat, updated_cfg) = render_keil_sysconfig_files(
            bat,
            cfg,
            Path::new(r"D:\ti\mspm0_sdk_2_10_00_04"),
            "2.10.00.04",
            Path::new(r"D:\TI Tools\sysconfig_1.28.0"),
        )
        .unwrap();

        assert!(updated_bat
            .contains(r#"set SYSCFG_PATH="D:\TI Tools\sysconfig_1.28.0\sysconfig_cli.bat""#));
        assert!(updated_cfg.contains("[Sysconfig v1.28.0 - MSPM0 SDK v2_10_00_04]"));
        assert!(updated_cfg.contains(r#"Command="D:\TI Tools\sysconfig_1.28.0\sysconfig_gui.bat""#));
        assert!(updated_cfg.contains(r"Initial Folder=D:\ti\mspm0_sdk_2_10_00_04"));
        assert!(updated_cfg.contains("Arguments=keep"));
    }

    #[test]
    fn maps_iqmath_from_the_ccs_build_and_rejects_missing_or_escaping_libraries() {
        let root = TempDir::new("iqmath");
        let sdk = root.join("MSPM0 SDK");
        let build = root.join("project/Debug");
        fs::create_dir_all(&build).unwrap();
        fs::write(build.join("makefile"), "").unwrap();
        fs::write(build.join("ccsObjs.opt"), "").unwrap();
        let project = root.join("project");
        let manifest = build.join("device.cmd.genlibs");
        let iq = "ti/iqmath/lib/ticlang/m0p/mathacl/mspm0g1x0x_g3x0x/iqmath.a";
        let keil = sdk.join("source/ti/iqmath/lib/keil/m0p/mathacl/mspm0g1x0x_g3x0x/iqmath.a");
        fs::write(&manifest, format!("-l\"{iq}\"\n-l\"{iq}\"\n-l\"ti/driverlib/lib/ticlang/m0p/mspm0g1x0x_g3x0x/driverlib.a\"\n")).unwrap();
        assert!(keil_sdk_libraries(&project, &sdk)
            .unwrap_err()
            .contains("iqmath.a"));
        fs::create_dir_all(keil.parent().unwrap()).unwrap();
        fs::write(&keil, "").unwrap();
        assert_eq!(keil_sdk_libraries(&project, &sdk).unwrap(), vec![keil]);
        fs::write(&manifest, "-l\"ti/../../outside/lib/ticlang/other.a\"").unwrap();
        assert!(keil_sdk_libraries(&project, &sdk)
            .unwrap_err()
            .contains("路径无效"));
    }

    #[test]
    fn configures_expanded_keil_template_at_compiler_and_before_make_nodes() {
        let root = TempDir::new("expanded-keil-template");
        let template = root.join("template/keil");
        let output = root.join("output");
        let sdk = root.join("MSPM0 SDK");
        let sysconfig = root.join("TI Tools/sysconfig_1.28.0");
        fs::create_dir_all(&template).unwrap();
        fs::create_dir_all(&output).unwrap();
        fs::create_dir_all(sdk.join(".metadata")).unwrap();
        fs::create_dir_all(&sysconfig).unwrap();
        fs::write(sdk.join(".metadata/product.json"), "{}").unwrap();
        fs::write(sysconfig.join("sysconfig_cli.bat"), "@echo off").unwrap();
        fs::write(template.join("startup_fixture.s"), "").unwrap();
        fs::write(template.join("fixture.sct"), "").unwrap();
        fs::write(
            template.join("fixture.uvprojx"),
            r#"<Project><Targets><Target><TargetName>fixture</TargetName><OutputName>fixture</OutputName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device><Vendor>Texas Instruments</Vendor><PackID>old</PackID><IncludePath>common-old</IncludePath><BeforeCompile><RunUserProg1>0</RunUserProg1><UserProg1Name /></BeforeCompile><BeforeMake><RunUserProg1>1</RunUserProg1><UserProg1Name>old command</UserProg1Name></BeforeMake></TargetCommonOption><TargetArmAds><Cads><VariousControls><Define>old</Define><IncludePath>compiler-old</IncludePath></VariousControls></Cads><LDads><ScatterFile>old</ScatterFile></LDads></TargetArmAds></TargetOption><Groups /></Target></Targets></Project>"#,
        )
        .unwrap();

        let (generated, _) = generate_keil(
            &ProjectInspection {
                kind: ProjectKind::Ccs,
                target_kind: ProjectKind::Keil,
                name: "fixture".into(),
                device: "MSPM0G3507".into(),
                files: Vec::new(),
                include_paths: Vec::new(),
                defines: Vec::new(),
                warnings: Vec::new(),
            },
            &ResourceInfo {
                sdk_version: "2.10.00.04".into(),
                pack_name: "MSPM0G1X0X_G3X0X_DFP".into(),
                pack_version: "1.3.1".into(),
                devices: vec!["MSPM0G3507".into()],
            },
            &ConversionRequest {
                project_path: path_text(&root),
                validated_project_path: None,
                project_kind: Some(ProjectKind::Ccs),
                sdk_path: path_text(&sdk),
                pack_path: String::new(),
                sysconfig_path: path_text(&sysconfig),
                output_path: path_text(&output),
                source_validated: true,
            },
            &root,
            &root.join("template"),
            &output,
            &[
                CopiedFile {
                    relative: "src/empty.syscfg".into(),
                    group: "SysConfig".into(),
                    file_type: "syscfg".into(),
                    excluded: false,
                },
                CopiedFile {
                    relative: "src/generated/ti_msp_dl_config.h".into(),
                    group: "SysConfig".into(),
                    file_type: "header".into(),
                    excluded: false,
                },
            ],
        )
        .unwrap();

        let xml = Element::parse(fs::File::open(output.join(&generated[0])).unwrap()).unwrap();
        let common = find_element(&xml, "TargetCommonOption").unwrap();
        let cads = find_element(&xml, "Cads").unwrap();
        assert_eq!(
            child_text(common, "IncludePath").as_deref(),
            Some("common-old")
        );
        let compiler_include = element_text(cads, "IncludePath").unwrap();
        assert!(compiler_include.contains("MSPM0 SDK\\source"));
        assert!(compiler_include.contains("src/generated"));
        let before_compile = find_element(common, "BeforeCompile").unwrap();
        assert_eq!(
            child_text(before_compile, "RunUserProg1").as_deref(),
            Some("0")
        );
        let before_make = find_element(common, "BeforeMake").unwrap();
        assert_eq!(
            child_text(before_make, "RunUserProg1").as_deref(),
            Some("1")
        );
        let command = child_text(before_make, "UserProg1Name").unwrap();
        assert!(command.starts_with("cmd.exe /D /C \"\""));
        assert!(command.contains("sysconfig_cli.bat\" -o \"$Psrc\\generated\""));
        assert!(command.contains(".metadata\\product.json\" --compiler keil"));
        assert!(command.ends_with("\"$Psrc\\empty.syscfg\"\""));
    }

    #[test]
    fn inspects_a_ccs_project_for_conversion() {
        let root = TempDir::new("inspect-ccs");
        fs::write(
            root.join(".project"),
            "<projectDescription><name>Blinky</name></projectDescription>",
        )
        .unwrap();
        fs::write(
            root.join(".cproject"),
            r#"<cproject><option superClass="compiler.DEFINE"><listOptionValue value="APP_DEBUG"/><listOptionValue value="__MSPM0G3507__"/></option><option superClass="compiler.INCLUDE_PATH"><listOptionValue value="${PROJECT_ROOT}/include"/></option></cproject>"#,
        )
        .unwrap();
        fs::write(root.join("main.c"), "int main(void) { return 0; }").unwrap();

        let result = inspect_project(&root).unwrap();
        assert_eq!(result.name, "Blinky");
        assert_eq!(result.device, "MSPM0G3507");
        assert_eq!(result.defines, ["APP_DEBUG", "__MSPM0G3507__"]);
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.target_kind, ProjectKind::Keil);
    }

    #[test]
    fn copy_sources_only_replaces_sdk_startup_files() {
        let root = TempDir::new("copy-ccs-startup");
        let output = TempDir::new("copy-ccs-output");
        fs::write(root.join(".cproject"), "<cproject>MSPM0G3507</cproject>").unwrap();
        fs::create_dir(root.join("startup_tools")).unwrap();
        let startup = "startup_MSPM0G350x_ticlang.c";
        let keep = [
            "startup_check.c",
            "startup_tools/app.h",
            "my_startup_test.c",
        ];
        for path in keep.into_iter().chain([startup]) {
            fs::write(root.join(path), "").unwrap();
        }
        let inspection = inspect_ccs(&root).unwrap();
        assert_eq!(inspection.warnings.len(), 1);
        assert!(inspection.warnings[0].contains(startup));
        copy_project_sources(&root, &inspection, &output).unwrap();
        for path in keep {
            assert!(output.join("src").join(path).is_file(), "{path}");
        }
        assert!(!output.join("src").join(startup).exists());
    }

    #[test]
    fn copy_sources_keeps_generated_files_without_active_syscfg() {
        let root = TempDir::new("copy-keil-syscfg");
        let project = synthetic_keil_project(&root);
        let mut inspection = inspect_keil(&project).unwrap();
        for name in [
            "startup_mspm0g350x_uvision.s",
            "ti_msp_dl_config.c",
            "ti_msp_dl_config.h",
            "my_ti_msp_dl_config.c",
            "board.syscfg",
        ] {
            fs::write(project.join(name), "").unwrap();
            inspection.files.push(ProjectFile {
                path: name.into(),
                group: "App".into(),
                file_type: source_type(Path::new(name)).unwrap().into(),
                excluded: false,
            });
        }
        for excluded in [true, false] {
            inspection.files.last_mut().unwrap().excluded = excluded;
            let output = TempDir::new("copy-keil-output");
            copy_project_sources(&project, &inspection, &output).unwrap();
            let src = output.join("src");
            assert!(!src.join("startup_mspm0g350x_uvision.s").exists());
            assert!(src.join("my_ti_msp_dl_config.c").is_file());
            assert_eq!(src.join("ti_msp_dl_config.c").is_file(), excluded);
            assert_eq!(src.join("ti_msp_dl_config.h").is_file(), excluded);
        }
    }

    #[test]
    fn ignores_ccs_source_directories_excluded_from_build() {
        let root = TempDir::new("inspect-ccs-exclusions");
        fs::create_dir_all(root.join("Drivers/DISABLED")).unwrap();
        fs::create_dir_all(root.join("Drivers/ACTIVE")).unwrap();
        fs::write(
            root.join(".project"),
            "<projectDescription><name>Blinky</name></projectDescription>",
        )
        .unwrap();
        fs::write(
            root.join(".cproject"),
            r#"<cproject><storageModule><configuration><sourceEntries><entry excluding="Drivers/DISABLED" flags="VALUE_WORKSPACE_PATH|RESOLVED" kind="sourcePath" name=""/></sourceEntries><option superClass="compiler.DEFINE"><listOptionValue value="__MSPM0G3507__"/></option></configuration></storageModule></cproject>"#,
        )
        .unwrap();
        fs::write(root.join("main.c"), "int main(void) { return 0; }").unwrap();
        fs::write(
            root.join("Drivers/DISABLED/disabled.c"),
            "void disabled(void) {}",
        )
        .unwrap();
        fs::write(
            root.join("Drivers/DISABLED/disabled.h"),
            "void disabled(void);",
        )
        .unwrap();
        fs::write(root.join("Drivers/ACTIVE/active.c"), "void active(void) {}").unwrap();

        let result = inspect_project(&root).unwrap();
        assert!(result
            .files
            .iter()
            .any(|file| file.path.ends_with("active.c")));
        assert!(!result
            .files
            .iter()
            .any(|file| file.path.ends_with("disabled.c")));
        assert!(result
            .files
            .iter()
            .any(|file| file.path.ends_with("disabled.h")));
    }

    #[test]
    fn warns_when_a_received_ccs_project_lacks_generated_sysconfig_files() {
        let root = TempDir::new("inspect-missing-sysconfig");
        fs::write(
            root.join(".project"),
            "<projectDescription><name>Blinky</name></projectDescription>",
        )
        .unwrap();
        fs::write(
            root.join(".cproject"),
            r#"<cproject><option superClass="compiler.DEFINE"><listOptionValue value="__MSPM0G3507__"/></option></cproject>"#,
        )
        .unwrap();
        fs::write(root.join("main.c"), "#include \"ti_msp_dl_config.h\"").unwrap();
        fs::write(root.join("demo.syscfg"), "// fixture").unwrap();

        let result = inspect_project(&root).unwrap();
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("ti_msp_dl_config.c/h") && warning.contains("发送方")));
    }

    #[test]
    fn inspects_a_keil_project_for_conversion() {
        let root = TempDir::new("inspect-keil");
        fs::write(root.join("main.c"), "int main(void) { return 0; }").unwrap();
        fs::write(
            root.join("Blinky.uvprojx"),
            r#"<Project><Targets><Target><TargetName>Blinky</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption><TargetArmAds><Cads><VariousControls><Define>APP_DEBUG;__MSPM0G3507__</Define><IncludePath>.;include</IncludePath></VariousControls></Cads></TargetArmAds></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
        )
        .unwrap();

        let result = inspect_project(&root).unwrap();
        assert_eq!(result.name, "Blinky");
        assert_eq!(result.device, "MSPM0G3507");
        assert_eq!(result.files[0].group, "App");
        assert_eq!(result.target_kind, ProjectKind::Ccs);
    }

    /// 回归：`.uvprojx` 的 <Groups> 几乎只列 .c/.s，头文件全靠 IncludePath 找。
    /// 解析时不补扫目录，转出来的 CCS 工程就一个头文件都没有，导入后满屏
    /// "could not open source file"，而转换本身报「成功」。
    #[test]
    fn collects_keil_headers_that_the_project_groups_never_list() {
        let root = TempDir::new("inspect-keil-headers");
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("Objects")).unwrap();
        fs::write(root.join("main.c"), "#include \"app.h\"").unwrap();
        fs::write(root.join("inc/app.h"), "#pragma once").unwrap();
        fs::write(root.join("inc/board.hpp"), "#pragma once").unwrap();
        // 构建产物目录里的头文件是上次编译的副本，不能收进来。
        fs::write(root.join("Objects/stale.h"), "#pragma once").unwrap();
        // Group 里偶尔确实会列头文件，这时不能重复收一次。
        fs::write(root.join("listed.h"), "#pragma once").unwrap();
        fs::write(
            root.join("Blinky.uvprojx"),
            r#"<Project><Targets><Target><TargetName>Blinky</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File><File><FileName>listed.h</FileName><FileType>5</FileType><FilePath>listed.h</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
        )
        .unwrap();

        let result = inspect_project(&root).unwrap();
        let headers: Vec<&str> = result
            .files
            .iter()
            .filter(|file| file.file_type == "header")
            .map(|file| file.path.as_str())
            .collect();

        assert!(headers.contains(&"inc/app.h"), "{headers:?}");
        assert!(headers.contains(&"inc/board.hpp"), "{headers:?}");
        assert!(
            !headers.iter().any(|path| path.contains("Objects")),
            "构建产物目录不该被收进来：{headers:?}"
        );
        assert_eq!(
            headers.iter().filter(|path| **path == "listed.h").count(),
            1,
            "Group 已列出的头文件不该重复收集：{headers:?}"
        );
    }

    /// 回归：文件清单原先从根节点递归收集，会命中每一个 Target 下的 <Groups>。
    /// Bootloader + App 这类多 Target 工程，两套源码被压进同一个 CCS 工程，链接报
    /// 重复符号，而且全程没有任何提示——其余字段却只取第一个 Target，自相矛盾。
    #[test]
    fn converts_only_the_first_target_of_a_multi_target_keil_project() {
        let root = TempDir::new("keil-multi-target");
        fs::write(root.join("app_main.c"), "int main(void){return 0;}").unwrap();
        fs::write(root.join("boot_main.c"), "int main(void){return 1;}").unwrap();
        fs::write(
            root.join("Multi.uvprojx"),
            r#"<Project><Targets>
                <Target><TargetName>App</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>app_main.c</FileName><FileType>1</FileType><FilePath>app_main.c</FilePath></File></Files></Group></Groups></Target>
                <Target><TargetName>Bootloader</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups><Group><GroupName>Boot</GroupName><Files><File><FileName>boot_main.c</FileName><FileType>1</FileType><FilePath>boot_main.c</FilePath></File></Files></Group></Groups></Target>
            </Targets></Project>"#,
        )
        .unwrap();

        let result = inspect_project(&root).unwrap();
        let sources: Vec<&str> = result
            .files
            .iter()
            .filter(|file| file.file_type == "source")
            .map(|file| file.path.as_str())
            .collect();

        assert!(sources.contains(&"app_main.c"), "{sources:?}");
        assert!(
            !sources.contains(&"boot_main.c"),
            "第二个 Target 的源文件被一起收进来了，会链接报重复符号：{sources:?}"
        );
        assert_eq!(result.name, "App");

        let warnings = result.warnings.join("\n");
        assert!(warnings.contains("2 个 Target"), "{warnings}");
        assert!(warnings.contains("Bootloader"), "{warnings}");
    }

    /// 回归：generate_ccs 原先无条件写 excludeFromBuild="false"，而 collect_keil_groups
    /// 从来不看 <IncludeInBuild>。互斥实现（lcd_st7789.c / lcd_ili9341.c 这种）会被一起
    /// 拉进构建，链接报重复定义。
    #[test]
    fn carries_keil_include_in_build_flags_over_to_ccs() {
        let root = TempDir::new("e2e-include-in-build");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        let project = root.join("keil_project");
        fs::create_dir_all(&project).unwrap();
        for name in ["main.c", "lcd_st7789.c", "lcd_ili9341.c", "legacy.c"] {
            fs::write(project.join(name), "int x;").unwrap();
        }
        // lcd_ili9341.c 被单独排除；Legacy 整个组被排除。
        fs::write(
            project.join("Blinky.uvprojx"),
            r#"<Project><Targets><Target><TargetName>Blinky</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups>
                <Group><GroupName>App</GroupName><Files>
                    <File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File>
                    <File><FileName>lcd_st7789.c</FileName><FileType>1</FileType><FilePath>lcd_st7789.c</FilePath></File>
                    <File><FileName>lcd_ili9341.c</FileName><FileType>1</FileType><FilePath>lcd_ili9341.c</FilePath><FileOption><CommonProperty><IncludeInBuild>0</IncludeInBuild></CommonProperty></FileOption></File>
                </Files></Group>
                <Group><GroupName>Legacy</GroupName><GroupOption><CommonProperty><IncludeInBuild>0</IncludeInBuild></CommonProperty></GroupOption><Files>
                    <File><FileName>legacy.c</FileName><FileType>1</FileType><FilePath>legacy.c</FilePath></File>
                </Files></Group>
            </Groups></Target></Targets></Project>"#,
        )
        .unwrap();

        let inspection = inspect_project(&project).unwrap();
        let excluded_of = |name: &str| {
            inspection
                .files
                .iter()
                .find(|file| file.path.ends_with(name))
                .unwrap_or_else(|| panic!("{name} 不在清单里"))
                .excluded
        };
        assert!(!excluded_of("main.c"));
        assert!(!excluded_of("lcd_st7789.c"));
        assert!(excluded_of("lcd_ili9341.c"), "文件级 IncludeInBuild 没读到");
        assert!(excluded_of("legacy.c"), "组级 IncludeInBuild 没读到");

        // 走完整转换，确认标记写进了 .projectspec。
        let output = root.join("output");
        let report = convert_project(&ConversionRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();
        let spec = report
            .generated_files
            .iter()
            .find(|path| path.ends_with(".projectspec"))
            .unwrap();
        let text = fs::read_to_string(output.join(spec)).unwrap();
        for line in text.lines().filter(|line| line.contains("<file")) {
            let excluded = line.contains(r#"excludeFromBuild="true""#);
            if line.contains("lcd_ili9341.c") || line.contains("legacy.c") {
                assert!(excluded, "被排除的文件没有标记：{line}");
            } else if line.contains("main.c") || line.contains("lcd_st7789.c") {
                assert!(!excluded, "参与构建的文件被误标成排除：{line}");
            }
        }
    }

    /// 回归：工程自带 ti_msp_dl_config.c/h 时，原先只就地打个补丁就 continue，
    /// 把它留在原来的相对位置。而 generate_keil 无条件把 BeforeMake 配成
    /// `-o "$Psrc\generated"`——用户在 Keil 里改了引脚、SysConfig 确实重新生成了配置，
    /// 编译的却还是老位置那份旧副本，而且没有任何报错。
    #[test]
    fn moves_existing_sysconfig_outputs_to_the_directory_sysconfig_regenerates_into() {
        let root = TempDir::new("sysconfig-relocate");
        let output = root.join("output");
        fs::create_dir_all(output.join("src")).unwrap();
        fs::write(output.join("src/project.syscfg"), "// fixture").unwrap();
        // 工程把生成文件放在 src/ 下（而不是 src/generated/）。
        fs::write(
            output.join("src/ti_msp_dl_config.h"),
            "#if defined(__TI_COMPILER_VERSION__)\n\
             #define SYSCONFIG_WEAK __attribute__((weak))\n\
             #elif defined(__GNUC__)\n\
             #define SYSCONFIG_WEAK __attribute__((weak))\n\
             #endif\n\
             void SYSCFG_DL_init(void);\n",
        )
        .unwrap();
        fs::write(
            output.join("src/ti_msp_dl_config.c"),
            "void SYSCFG_DL_init(void){}",
        )
        .unwrap();

        let mut copied = vec![
            CopiedFile {
                relative: "src/project.syscfg".into(),
                group: "SysConfig".into(),
                file_type: "syscfg".into(),
                excluded: false,
            },
            CopiedFile {
                relative: "src/ti_msp_dl_config.h".into(),
                group: "SysConfig".into(),
                file_type: "header".into(),
                excluded: false,
            },
            CopiedFile {
                relative: "src/ti_msp_dl_config.c".into(),
                group: "SysConfig".into(),
                file_type: "source".into(),
                excluded: false,
            },
        ];

        include_ccs_sysconfig_outputs(&root, &output, &mut copied).unwrap();

        // 清单里的相对路径要更新到 SysConfig 实际会重新生成的位置。
        let paths: Vec<&str> = copied.iter().map(|file| file.relative.as_str()).collect();
        assert!(
            paths.contains(&"src/generated/ti_msp_dl_config.h"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"src/generated/ti_msp_dl_config.c"),
            "{paths:?}"
        );
        // 磁盘上也要真的搬过去，旧位置不能留下副本——否则 IncludePath 里两份都在，
        // 编译器先找到哪份全看顺序。
        assert!(output.join("src/generated/ti_msp_dl_config.h").is_file());
        assert!(output.join("src/generated/ti_msp_dl_config.c").is_file());
        assert!(
            !output.join("src/ti_msp_dl_config.h").exists(),
            "旧副本没删掉"
        );
        assert!(
            !output.join("src/ti_msp_dl_config.c").exists(),
            "旧副本没删掉"
        );
        // 搬完仍要打上 ArmClang 兼容补丁。
        let header = fs::read_to_string(output.join("src/generated/ti_msp_dl_config.h")).unwrap();
        assert!(header.contains("__ARMCC_VERSION"), "{header}");
    }

    /// 全仓唯一改用户机器持久状态的写路径，回滚语义必须钉死。
    ///
    /// 回归两点：(1) 原先 `written.iter().all(...)` 只删本次刚写进去的值，而
    /// choose_keil_tool_slot 会复用上次配过的槽位（own_slot），那里本来就有整套旧值——
    /// 只删一部分会在 Keil Tools 菜单里留下「有标题、没命令」的坏项，下次还会被按
    /// Mtx 前缀重新认领；(2) `all` 遇到第一个 false 就短路，剩下的值再没人删。
    #[test]
    fn rolls_back_the_whole_slot_when_a_registry_write_fails() {
        use std::cell::RefCell;

        let written = RefCell::new(Vec::<String>::new());
        let removed = RefCell::new(Vec::<String>::new());
        // 第三个值（Mex7）写失败。
        let result = write_keil_tool_slot_with(
            |name, _kind, _value| {
                if name == "Mex7" {
                    return Err("写入 Keil Tools 配置项 Mex7 失败".into());
                }
                written.borrow_mut().push(name.to_string());
                Ok(())
            },
            |name| {
                removed.borrow_mut().push(name.to_string());
                Ok(())
            },
            7,
            "C:\\sdk",
            "cmd",
            "args",
            "TI工具箱 SysConfig",
        );

        assert_eq!(result.unwrap_err(), "写入 Keil Tools 配置项 Mex7 失败");
        assert_eq!(written.borrow().as_slice(), ["Mfg7", "Mid7"]);
        // 删的是整个槽位的 5 个值，不是只删刚写的那 2 个。
        assert_eq!(
            removed.borrow().as_slice(),
            ["Mfg7", "Mid7", "Mex7", "Mag7", "Mtx7"]
        );
    }

    /// 清理本身失败时，要在错误里明确告诉用户去手动删哪一项；
    /// 而且第一个删除失败之后，剩下的值仍然要继续尝试删（原先 all 会短路）。
    #[test]
    fn keeps_deleting_and_reports_the_slot_when_rollback_itself_fails() {
        use std::cell::RefCell;

        let removed = RefCell::new(Vec::<String>::new());
        let result = write_keil_tool_slot_with(
            |name, _kind, _value| {
                if name == "Mtx4" {
                    return Err("写入失败".into());
                }
                Ok(())
            },
            |name| {
                removed.borrow_mut().push(name.to_string());
                // 第一个就删不掉，后面的仍然必须被尝试。
                if name == "Mfg4" {
                    return Err("清理失败".into());
                }
                Ok(())
            },
            4,
            "",
            "",
            "",
            "",
        );

        let error = result.unwrap_err();
        assert!(error.contains("未能清理已写入的部分"), "{error}");
        assert!(error.contains("第 4 项"), "{error}");
        assert_eq!(
            removed.borrow().as_slice(),
            ["Mfg4", "Mid4", "Mex4", "Mag4", "Mtx4"],
            "第一个删除失败后短路了，剩下的值没人清理"
        );
    }

    /// 全部写成功时不该有任何删除动作，5 个值也要按 Keil 期望的名字和类型写全。
    #[test]
    fn writes_all_five_slot_values_and_never_rolls_back_on_success() {
        use std::cell::RefCell;

        let written = RefCell::new(Vec::<(String, String, String)>::new());
        let removed = RefCell::new(0usize);
        write_keil_tool_slot_with(
            |name, kind, value| {
                written
                    .borrow_mut()
                    .push((name.into(), kind.into(), value.into()));
                Ok(())
            },
            |_name| {
                *removed.borrow_mut() += 1;
                Ok(())
            },
            2,
            "D:\\ti\\sdk",
            "\"D:\\ti\\sysconfig_gui.bat\"",
            "--compiler keil",
            "TI工具箱 SysConfig - SDK 2.10.00.04",
        )
        .unwrap();

        let written = written.borrow();
        let names: Vec<&str> = written.iter().map(|(name, _, _)| name.as_str()).collect();
        assert_eq!(names, ["Mfg2", "Mid2", "Mex2", "Mag2", "Mtx2"]);
        // Mfg 是 Keil 用来标识工具类型的 DWORD，其余四个是字符串。
        assert_eq!(written[0].1, "REG_DWORD");
        assert_eq!(written[0].2, "2304");
        assert!(written[1..].iter().all(|(_, kind, _)| kind == "REG_SZ"));
        assert_eq!(written[2].2, "\"D:\\ti\\sysconfig_gui.bat\"");
        assert_eq!(*removed.borrow(), 0, "成功路径不该有任何删除动作");
    }

    /// 系统程序必须用 System32 的绝对路径启动。Rust 在 Windows 上对不含路径分隔符的
    /// 程序名会先搜「当前 exe 所在目录」再搜 PATH，而便携版常被解压到「下载」目录直接
    /// 运行——同目录里放一个 reg.exe 就能在用户点「自动检测」时被执行。
    #[test]
    fn resolves_system_executables_under_system32() {
        let reg = system32("reg.exe");
        assert!(reg.is_absolute(), "{}", reg.display());
        assert!(
            reg.parent()
                .and_then(|parent| parent.file_name())
                .is_some_and(|name| name.eq_ignore_ascii_case("System32")),
            "{}",
            reg.display()
        );
        // 这台机器上它必须真的存在，否则所有注册表操作都会失败。
        #[cfg(windows)]
        assert!(reg.is_file(), "{} 不存在", reg.display());

        // SystemRoot 缺失时退回 C:\Windows，而不是退化成相对路径——那样又会走回
        // 「先搜当前目录」的老路，等于这道加固白做。
        let fallback = system32_under(None, "cmd.exe");
        assert!(fallback.is_absolute(), "{}", fallback.display());
        assert_eq!(fallback, PathBuf::from(r"C:\Windows\System32\cmd.exe"));
        // 自定义 SystemRoot（有些企业镜像装在 D 盘）要被尊重。
        assert_eq!(
            system32_under(Some(PathBuf::from(r"D:\Windows")), "reg.exe"),
            PathBuf::from(r"D:\Windows\System32\reg.exe")
        );
    }

    /// 回归：原先只看**第一处** `MSPM0`，凑不满长度就直接放弃。而 .cproject 里
    /// `${COM_TI_MSPM0_SDK_INSTALL_DIR}` 这种宏很可能排在真正的器件号前面，
    /// 于是一个明明写着 MSPM0G3507 的工程会被判成「无法识别 MSPM0 芯片」而拒绝转换。
    #[test]
    fn finds_the_device_even_when_a_macro_mentions_mspm0_first() {
        // 宏在前、器件号在后。
        assert_eq!(
            find_device("${COM_TI_MSPM0_SDK_INSTALL_DIR}/source ... Device=MSPM0G3507"),
            Some("MSPM0G3507".into())
        );
        // 只有宏、没有真正的器件号时仍然返回 None，不能瞎猜。
        assert_eq!(find_device("${COM_TI_MSPM0_SDK_INSTALL_DIR}"), None);
        // 常规情况不受影响。
        assert_eq!(find_device("MSPM0G3507"), Some("MSPM0G3507".into()));
        assert_eq!(find_device("no device here"), None);
    }

    /// 两代 CCS 生成的工程都要能识别出器件，而且不能依赖「器件号恰好排在
    /// `${COM_TI_MSPM0_SDK_INSTALL_DIR}` 前面」这个文件生成顺序上的巧合。
    ///
    /// 真机对比过 CCS 12.8.0（Eclipse）和 CCS 21（Theia）建的工程：
    /// 前者 `.ccsproject` 有 `deviceVariant`、后者完全没有这个字段，
    /// 但两者的 `.cproject` 里都有 `DEVICE_CONFIGURATION_ID=Cortex M.MSPM0G3507`。
    #[test]
    fn reads_the_device_from_the_explicit_keys_both_ccs_generations_write() {
        // CCS 12 / CCS 21 的 .cproject 形状。
        let cproject = r#"<listOptionValue value="DEVICE_CONFIGURATION_ID=Cortex M.MSPM0G3507"/>
            <listOptionValue value="__MSPM0G3507__"/>
            <listOptionValue value="${COM_TI_MSPM0_SDK_INSTALL_DIR}/source"/>"#;
        assert_eq!(find_device(cproject), Some("MSPM0G3507".into()));

        // CCS 12 的 .ccsproject 独有字段。
        let ccsproject = r#"<deviceVariant value="Cortex M.MSPM0G3507"/>"#;
        assert_eq!(find_device(ccsproject), Some("MSPM0G3507".into()));

        // 关键：SDK 宏排在明确的键**前面**时也必须拿对——纯靠全文顺序会翻车。
        let macro_first = r#"<listOptionValue value="${COM_TI_MSPM0_SDK_INSTALL_DIR}/source/ti/driverlib"/>
            <listOptionValue value="DEVICE_CONFIGURATION_ID=Cortex M.MSPM0G3507"/>"#;
        assert_eq!(find_device(macro_first), Some("MSPM0G3507".into()));

        // 明确的键存在但器件号残缺时，退回全文扫描而不是直接放弃。
        let fallback = r#"<deviceVariant value=""/><listOptionValue value="__MSPM0G3507__"/>"#;
        assert_eq!(find_device(fallback), Some("MSPM0G3507".into()));
    }

    /// 回归：补丁原先靠字面量 `defined(__GNUC__)` 匹配，匹配不上就返回 Err 一路冒泡
    /// 终止整个 convert_project——SysConfig 换个版本写成 `defined (__GNUC__)`
    /// （多一个空格）就会让转换彻底失败，用户连「跳过继续」的出路都没有。
    #[test]
    fn patches_sysconfig_header_tolerating_whitespace_and_degrades_to_a_warning() {
        let root = TempDir::new("armclang-compat");

        // 带空格的写法也要能补上。
        let spaced = root.join("spaced.h");
        fs::write(
            &spaced,
            "#if defined(__TI_COMPILER_VERSION__)\n\
             #define SYSCONFIG_WEAK __attribute__((weak))\n\
             #elif defined (__GNUC__)\n\
             #define SYSCONFIG_WEAK __attribute__((weak))\n\
             #endif\n",
        )
        .unwrap();
        assert_eq!(
            make_sysconfig_header_armclang_compatible(&spaced).unwrap(),
            None
        );
        let patched = fs::read_to_string(&spaced).unwrap();
        assert!(patched.contains("__ARMCC_VERSION"), "{patched}");

        // 完全不认识的写法：降级成警告，不能让整个转换失败。
        let odd = root.join("odd.h");
        fs::write(&odd, "#define SYSCONFIG_WEAK __weak\n").unwrap();
        let warning = make_sysconfig_header_armclang_compatible(&odd)
            .unwrap()
            .expect("应当给出警告而不是静默通过");
        assert!(warning.contains("SYSCONFIG_WEAK"), "{warning}");
        assert!(
            warning.contains("__ARMCC_VERSION"),
            "提示要能指导用户：{warning}"
        );
        // 文件不该被改动。
        assert_eq!(
            fs::read_to_string(&odd).unwrap(),
            "#define SYSCONFIG_WEAK __weak\n"
        );

        // 已经兼容过的文件不重复处理。
        let done = root.join("done.h");
        let already = "#if defined(__GNUC__) || defined(__clang__)\n#define SYSCONFIG_WEAK x\n";
        fs::write(&done, already).unwrap();
        assert_eq!(
            make_sysconfig_header_armclang_compatible(&done).unwrap(),
            None
        );
        assert_eq!(fs::read_to_string(&done).unwrap(), already);
    }

    /// CCS 20/21 自带的 SysConfig 只有 `sysconfig_cli.bat`，GUI 已经并进 Theia、
    /// 不再单独提供启动脚本。转换只需要 CLI，一键配置 Keil Tools 才需要 GUI——
    /// 用同一套「两个都得有」的判据，装了 CCS 21 的用户会被告知「未找到 SysConfig」，
    /// 转出来的 Keil 工程也拿不到构建前自动重新生成配置那一步。
    #[test]
    fn accepts_a_cli_only_sysconfig_for_conversion_but_not_for_the_keil_tools_menu() {
        let root = TempDir::new("sysconfig-need");

        // CCS 21 的形态：只有 CLI。
        let cli_only = root.join("sysconfig_1.28.0");
        fs::create_dir_all(&cli_only).unwrap();
        fs::write(cli_only.join("sysconfig_cli.bat"), "@echo off").unwrap();
        assert_eq!(
            normalize_sysconfig_path(&cli_only, SysConfigNeed::Convert),
            Some(cli_only.clone()),
            "转换只需要 CLI"
        );
        assert_eq!(
            normalize_sysconfig_path(&cli_only, SysConfigNeed::KeilTools),
            None,
            "写 Keil Tools 菜单必须有 GUI"
        );

        // 独立安装的完整 SysConfig：两个都有，两种用途都成立。
        let full = root.join("sysconfig_1.26.2");
        fs::create_dir_all(&full).unwrap();
        fs::write(full.join("sysconfig_cli.bat"), "@echo off").unwrap();
        fs::write(full.join("sysconfig_gui.bat"), "@echo off").unwrap();
        assert_eq!(
            normalize_sysconfig_path(&full, SysConfigNeed::Convert),
            Some(full.clone())
        );
        assert_eq!(
            normalize_sysconfig_path(&full, SysConfigNeed::KeilTools),
            Some(full.clone())
        );

        // 连 CLI 都没有的目录，两种用途都不认。
        let empty = root.join("sysconfig_0.0.0");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            normalize_sysconfig_path(&empty, SysConfigNeed::Convert),
            None
        );
        assert_eq!(
            normalize_sysconfig_path(&empty, SysConfigNeed::KeilTools),
            None
        );

        // 直接指到某个 .bat 文件也要能归一化到它所在目录。
        assert_eq!(
            normalize_sysconfig_path(&full.join("sysconfig_gui.bat"), SysConfigNeed::KeilTools),
            Some(full.clone())
        );
        assert_eq!(
            normalize_sysconfig_path(&cli_only.join("sysconfig_cli.bat"), SysConfigNeed::Convert),
            Some(cli_only)
        );
    }

    /// 装了两代 CCS 的机器上，SysConfig 必须挑当前这套 CCS 自带的那一份。
    ///
    /// 原先把所有根的候选混在一起按版本号取最大：指定 CCS 12.8.1 却会拿到 CCS 21
    /// 的 SysConfig。而 README 明确说过版本要和原工程一致，否则生成文件、外设配置
    /// 或构建结果都可能对不上（真机上装了 12.8.1 和 21.0.0，实测踩到）。
    #[test]
    fn prefers_the_sysconfig_bundled_with_the_selected_ccs() {
        let root = TempDir::new("sysconfig-per-ccs");

        // 两套 CCS，各自带一份版本不同的 SysConfig。
        for (ccs, version) in [
            ("ccs1281", "sysconfig_1.21.0"),
            ("ccs2100", "sysconfig_1.28.0"),
        ] {
            let bundled = root.join(ccs).join("ccs/utils").join(version);
            fs::create_dir_all(&bundled).unwrap();
            fs::write(bundled.join("sysconfig_cli.bat"), "@echo off").unwrap();
            let eclipse = root.join(ccs).join("ccs/eclipse");
            fs::create_dir_all(&eclipse).unwrap();
        }

        let old_exe = root.join("ccs1281/ccs/eclipse/eclipsec.exe");
        fs::write(&old_exe, "").unwrap();
        let found = discover_sysconfig("", Some(&old_exe), SysConfigNeed::Convert).unwrap();
        assert!(
            found.ends_with("sysconfig_1.21.0"),
            "选了 CCS 12.8.1 却拿到 {found:?}"
        );

        let new_exe = root.join("ccs2100/ccs/eclipse/ccs-serverc.exe");
        fs::write(&new_exe, "").unwrap();
        let found = discover_sysconfig("", Some(&new_exe), SysConfigNeed::Convert).unwrap();
        assert!(
            found.ends_with("sysconfig_1.28.0"),
            "选了 CCS 21.0.0 却拿到 {found:?}"
        );
    }

    /// 自动检测「先找到先用」不按版本挑（CCS 12 建的工程通常还得用 CCS 12 打开），
    /// 所以要把发现的全部安装回传给界面做下拉切换，让用户自己选。
    ///
    /// 这条不依赖本机装了什么：只校验回传结构本身是否自洽。
    #[test]
    fn reports_every_discovered_ccs_installation_for_the_picker() {
        let installations = list_ccs_installations();
        for item in &installations {
            assert!(!item.path.is_empty(), "{item:?}");
            assert!(!item.name.is_empty(), "{item:?}");
            // name 必须是 path 的最后一段，界面直接拿它当下拉项文本。
            assert!(
                item.path.replace('/', "\\").ends_with(&item.name),
                "name 应当是 path 的目录名：{item:?}"
            );
            assert!(
                Path::new(&item.path).is_dir(),
                "回传了不存在的目录：{item:?}"
            );
        }
        // 同一套 CCS 不能因为 eclipse\ 和 theia\ 各有一个可执行文件而被数成两套。
        let mut paths: Vec<&str> = installations.iter().map(|i| i.path.as_str()).collect();
        let before = paths.len();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(before, paths.len(), "回传了重复的安装：{installations:?}");
    }

    /// 工程树里挂 junction 指向共享驱动源码，在嵌入式项目里很常见。
    ///
    /// Windows 上 junction 的 `file_type()` 既不是 file 也不是 dir——本机实测
    /// `file_type().is_dir()` 是 false、`path.is_dir()` 是 true、`is_symlink()` 是 true。
    /// 原先七个目录遍历里有六个只判 `file_type().is_dir()`，会把链接后面那半棵树
    /// **整个跳过**：转换悄悄少一批 .c，转出的工程链接报未定义符号，而转换本身报
    /// 「成功」。现在统一走 should_descend。
    #[test]
    #[cfg(windows)]
    fn walks_into_junctions_so_shared_sources_are_not_silently_dropped() {
        let root = TempDir::new("junction-walk");
        let real = root.join("shared");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("driver.c"), "int driver(void){return 0;}").unwrap();
        fs::write(real.join("driver.h"), "#pragma once\n").unwrap();

        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("main.c"), "int main(void){return 0;}").unwrap();

        // 用 mklink /J 建 junction；建不了（权限/文件系统不支持）就跳过，
        // 不能让这条测试在别人机器上莫名其妙地红。
        let link = project.join("vendor");
        let created = console_command(system32("cmd.exe"))
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .is_ok_and(|output| output.status.success());
        if !created {
            return;
        }

        // 前提：这个 junction 确实会让 file_type().is_dir() 说谎。
        let entry = fs::read_dir(&project)
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| entry.file_name() == "vendor")
            .expect("junction 没建出来");
        let file_type = entry.file_type().unwrap();
        assert!(!file_type.is_dir(), "junction 的 file_type 不该是 dir");
        assert!(
            should_descend(&entry, &file_type, LinkPolicy::Follow),
            "Follow 策略下必须跟进去"
        );
        // 另一半同样重要：find_ccs_build_dir 刻意不跟链接（工程里常有指向 SDK 的
        // 链接，跟下去等于顺手把半个 C:\ti 走一遍），这条策略不能被「统一判据」抹掉。
        assert!(
            !should_descend(&entry, &file_type, LinkPolicy::RealDirsOnly),
            "RealDirsOnly 策略下不该跟进链接"
        );

        // 全目录遍历（CCS 方向收源文件走的就是这条）要能看到链接后面的文件。
        let mut files = Vec::new();
        collect_local_sources(&project, &project, &[], &mut files).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert!(
            paths.iter().any(|path| path.ends_with("main.c")),
            "{paths:?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("driver.c")),
            "junction 后面的源文件被漏掉了：{paths:?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("driver.h")),
            "junction 后面的头文件被漏掉了：{paths:?}"
        );
    }

    /// 单 Target 工程不该冒出多 Target 的警告。
    #[test]
    fn does_not_warn_about_targets_for_a_single_target_project() {
        let root = TempDir::new("keil-single-target");
        fs::write(root.join("main.c"), "int main(void){return 0;}").unwrap();
        fs::write(
            root.join("Solo.uvprojx"),
            r#"<Project><Targets><Target><TargetName>Solo</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
        )
        .unwrap();

        let result = inspect_project(&root).unwrap();
        assert!(
            !result.warnings.iter().any(|value| value.contains("Target")),
            "{:?}",
            result.warnings
        );
    }

    /// 工程目录之外的 include 目录不会随工程复制，转换后必然丢失，得让用户知道。
    #[test]
    fn reports_include_paths_that_leave_the_project_directory() {
        let root = TempDir::new("keil-include-paths");
        let escaping = escaping_include_paths(
            &root,
            &root,
            &[
                ".".into(),
                "inc".into(),
                "./drivers/inc".into(),
                // 爬出工程根的相对路径
                "../common/inc".into(),
                // 先进后出、净深度没有出界，不算逃逸
                "drivers/../inc".into(),
                // 绝对路径与 UNC
                r"C:\ti\mspm0_sdk\source".into(),
                r"\\server\share\inc".into(),
                "".into(),
            ],
        );

        assert!(
            escaping.contains(&"../common/inc".to_string()),
            "{escaping:?}"
        );
        assert!(
            escaping.contains(&r"C:\ti\mspm0_sdk\source".to_string()),
            "{escaping:?}"
        );
        assert!(
            escaping.contains(&r"\\server\share\inc".to_string()),
            "{escaping:?}"
        );
        assert!(!escaping.contains(&"inc".to_string()), "{escaping:?}");
        assert!(
            !escaping.contains(&"drivers/../inc".to_string()),
            "净深度没出界不该报：{escaping:?}"
        );
        assert!(
            !escaping.iter().any(|value| value.is_empty()),
            "{escaping:?}"
        );
    }

    #[test]
    fn safe_source_path_keeps_ordinary_paths_under_src() {
        assert_eq!(safe_source_path("main.c"), PathBuf::from("src/main.c"));
        assert_eq!(
            safe_source_path("drivers/uart/uart.c"),
            PathBuf::from("src/drivers/uart/uart.c")
        );
        // CurDir 应当被静默丢弃，而不是当成一层目录。
        assert_eq!(
            safe_source_path("./drivers/./uart.c"),
            PathBuf::from("src/drivers/uart.c")
        );
    }

    #[test]
    fn safe_source_path_diverts_escaping_paths_into_src_external() {
        assert_eq!(
            safe_source_path("../evil.c"),
            PathBuf::from("src/external/evil.c")
        );
        assert_eq!(
            safe_source_path("../../../../etc/passwd"),
            PathBuf::from("src/external/etc/passwd")
        );
        // components() 不会化简 ..，中途的 .. 同样要触发改道。
        assert_eq!(
            safe_source_path("drivers/../../escape.c"),
            PathBuf::from("src/external/drivers/escape.c")
        );
        assert_eq!(
            safe_source_path("/etc/passwd"),
            PathBuf::from("src/external/etc/passwd")
        );
    }

    #[cfg(windows)]
    #[test]
    fn safe_source_path_diverts_windows_absolute_and_unc_paths() {
        assert_eq!(
            safe_source_path(r"C:\Windows\System32\evil.c"),
            PathBuf::from("src/external/Windows/System32/evil.c")
        );
        assert_eq!(
            safe_source_path(r"\\server\share\evil.c"),
            PathBuf::from("src/external/evil.c")
        );
        assert_eq!(
            safe_source_path(r"..\..\evil.c"),
            PathBuf::from("src/external/evil.c")
        );
    }

    /// 这是把不可信的 .uvprojx / .projectspec 里声明的文件路径映射到输出目录时
    /// 唯一的净化点，所以单独断言「无论输入什么，结果都留在 src/ 里面」。
    #[test]
    fn safe_source_path_never_escapes_src() {
        let hostile = [
            "..",
            "../..",
            "./../..",
            "/",
            "/../../root/.ssh/id_rsa",
            r"C:\",
            r"C:\..\..\Windows",
            r"\\?\C:\Windows\evil.c",
            "a/../../../../../../../../tmp/evil.c",
            "",
        ];
        for input in hostile {
            let result = safe_source_path(input);
            assert!(
                result.starts_with("src"),
                "{input:?} 逃出了 src/：{result:?}"
            );
            assert!(
                !result.components().any(|c| matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )),
                "{input:?} 的结果里仍残留可逃逸的组件：{result:?}"
            );
        }
    }

    /// 转换主链路的守门测试，**不带 `#[ignore]`，CI 每次都会跑**。
    ///
    /// 三个真实 SDK 的端到端用例全是 `#[ignore]`，于是 `ensure_output_available` /
    /// `staging_path` / `ScopedDir` / `copy_project_sources` / `generate_ccs` / 改名交付
    /// 这一整条链路在 CI 里一行都没执行过——有人把 `fs::remove_dir` 改成
    /// `remove_dir_all`（绕过「输出目录必须为空」的保护、删掉用户已有内容），
    /// 三个 job 依然全绿。用合成 SDK 把这条链路钉住。
    #[test]
    fn converts_a_keil_project_against_a_synthetic_sdk() {
        let root = TempDir::new("e2e-keil-to-ccs");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        let project = synthetic_keil_project(&root);
        let output = root.join("output");

        let report = convert_project(&ConversionRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();

        assert_eq!(report.source_kind, ProjectKind::Keil);
        assert_eq!(report.target_kind, ProjectKind::Ccs);
        assert_eq!(report.device, "MSPM0G3507");

        // 源文件落地。
        assert!(output.join("src/main.c").is_file(), "主源文件没有落地");
        // 头文件也要落地：Group 里根本没列它，靠 collect_keil_headers 补扫。
        assert!(
            output.join("src/inc/app.h").is_file(),
            "Group 未列出的头文件没有被复制，转出的工程会编译不过"
        );
        // 生成了 .projectspec，且 -I 覆盖到头文件所在目录。
        let projectspec = report
            .generated_files
            .iter()
            .find(|path| path.ends_with(".projectspec"))
            .expect("没有生成 .projectspec");
        let text = fs::read_to_string(output.join(projectspec)).unwrap();
        assert!(
            text.contains("-I${PROJECT_ROOT}/src/inc"),
            "头文件目录没有进 include path：{text}"
        );
        assert!(text.contains("-DAPP_DEBUG"), "宏定义没有带过去：{text}");

        // 暂存目录必须已经改名交付，不能留在输出目录旁边。
        let leftovers: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("ti-toolbox-"))
            .collect();
        assert!(leftovers.is_empty(), "暂存目录残留：{leftovers:?}");
    }

    /// 工程描述文件是不可信输入。Windows 上 `root.join("C:\\...")` 会整体替换成那个
    /// 绝对路径，`..\` 也照常上行——别人发来的 .uvprojx 可以借此让转换把磁盘上任意
    /// 文件收进输出，用户再把结果打包发回去。
    #[test]
    fn refuses_source_paths_that_escape_the_project_directory() {
        let root = TempDir::new("e2e-path-escape");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        let project = synthetic_keil_project(&root);
        let output = root.join("output");

        // 「机密」文件放在工程根的**上两层**。只上一层是合法布局——TI SDK 自带的
        // Keil 样例就是 `keil\x.uvprojx` + `..\empty.c`，挡掉它等于官方工程一个都转不了。
        // 所以这里要验证的是「再往上就不行」，以及绝对路径一律不行。
        let secret = root.parent().unwrap().join("ti-toolbox-escape-secret.c");
        fs::write(&secret, "const char *token = \"do-not-leak\";\n").unwrap();
        let absolute = secret.to_string_lossy().replace('/', "\\");

        // 一个爬两层的相对路径、一个绝对路径，外加一个根本不存在的文件。
        fs::write(
            project.join("Blinky.uvprojx"),
            format!(
                r#"<Project><Targets><Target><TargetName>Blinky</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File><File><FileName>secret.c</FileName><FileType>1</FileType><FilePath>..\..\{}</FilePath></File><File><FileName>abs.c</FileName><FileType>1</FileType><FilePath>{}</FilePath></File><File><FileName>ghost.c</FileName><FileType>1</FileType><FilePath>ghost.c</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
                secret.file_name().unwrap().to_string_lossy(),
                absolute,
            ),
        )
        .unwrap();

        let report = convert_project(&ConversionRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();

        // 越界文件不能出现在输出里的任何位置。
        let leaked: Vec<String> = list_relative_files(&output)
            .unwrap()
            .into_iter()
            .filter(|path| path.to_ascii_lowercase().contains("secret"))
            .collect();
        assert!(leaked.is_empty(), "工程外的文件被打包进输出：{leaked:?}");

        // 两类跳过都要有警告，不能静默。
        let warnings = report.warnings.join("\n");
        assert!(warnings.contains("工程目录之外"), "{warnings}");
        assert!(warnings.contains("secret.c"), "{warnings}");
        assert!(warnings.contains("ghost.c"), "{warnings}");

        // 正常文件照常复制。
        assert!(output.join("src/main.c").is_file());
        // 探针文件建在 temp 根下（要爬两层才够得着），得单独清掉。
        let _ = fs::remove_file(&secret);
    }

    /// 回归：TI SDK 自带的 Keil 样例是 `<工程根>/keil/x.uvprojx` + `..\empty.c` 这个布局，
    /// 用户既可以直接选择 keil\ 子目录，也可以在混合目录中手动指定 Keil 方向。边界只锁到
    /// .uvprojx 所在目录的话，官方样例工程一个都转不了（真机跑 SDK 2.10.00.04 的 empty 样例时踩到）。
    #[test]
    fn converts_the_layout_ti_ships_where_sources_live_one_level_above_the_uvprojx() {
        let root = TempDir::new("e2e-ti-layout");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        // 工程根放源文件，.uvprojx 单独放在 keil\ 子目录里。
        let family = root.join("empty");
        let keil = family.join("keil");
        let ticlang = family.join("ticlang");
        fs::create_dir_all(&keil).unwrap();
        fs::create_dir_all(&ticlang).unwrap();
        fs::write(
            ticlang.join("empty.projectspec"),
            r#"<projectSpec><project name="empty_ccs" device="MSPM0G3507" toolChain="TICLANG"/></projectSpec>"#,
        )
        .unwrap();
        fs::write(
            family.join("empty.c"),
            "#include \"cfg.h\"\nint main(void){return 0;}",
        )
        .unwrap();
        fs::write(family.join("cfg.h"), "#pragma once\n").unwrap();
        fs::create_dir_all(root.join("source")).unwrap();
        fs::write(root.join("source/secret.h"), "#pragma once\n").unwrap();
        fs::write(
            keil.join("empty_LP_MSPM0G3507_nortos_keil.uvprojx"),
            r#"<Project><Targets><Target><TargetName>empty</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device><IncludePath></IncludePath></TargetCommonOption><TargetArmAds><Cads><VariousControls><IncludePath>..;../../source</IncludePath></VariousControls></Cads></TargetArmAds></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>empty.c</FileName><FileType>1</FileType><FilePath>..\empty.c</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
        )
        .unwrap();

        let output = root.join("output");
        let report = convert_project(&ConversionRequest {
            // 在同时存在 CCS 与 Keil 的根目录手动指定 Keil 方向。
            project_path: family.to_string_lossy().into_owned(),
            project_kind: Some(ProjectKind::Keil),
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();

        // 上一层的源文件和头文件都要被带过来，且不能报成「工程目录之外」。
        let files = list_relative_files(&output).unwrap();
        assert!(
            files.iter().any(|path| path.ends_with("empty.c")),
            "上一层的源文件没被复制：{files:?}"
        );
        assert!(
            files.iter().any(|path| path.ends_with("cfg.h")),
            ".uvprojx 未列出的上一层头文件没被补扫：{files:?}"
        );
        assert!(
            !files.iter().any(|path| path.ends_with("secret.h")),
            "越过一层工程根的头文件不该被复制：{files:?}"
        );
        let warnings = report.warnings.join("\n");
        let include_warning = report
            .warnings
            .iter()
            .find(|warning| warning.contains("include 目录"))
            .expect("越过一层工程根的 include 路径应有警告");
        assert_eq!(
            include_warning.rsplit('：').next(),
            Some("../../source"),
            "合法的 .. 不应告警：{warnings}"
        );
    }

    /// 少几个头文件还能救，少一大半源文件就是工程层级对不上，转出来必然链接失败——
    /// 与其交付一个「转换成功」的残缺工程，不如当场停下来。
    #[test]
    fn stops_when_most_source_files_cannot_be_located() {
        let root = TempDir::new("e2e-mostly-missing");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        let project = synthetic_keil_project(&root);
        let output = root.join("output");

        // 四个源文件里只有 main.c 真的存在。
        fs::write(
            project.join("Blinky.uvprojx"),
            r#"<Project><Targets><Target><TargetName>Blinky</TargetName><TargetOption><TargetCommonOption><Device>MSPM0G3507</Device></TargetCommonOption></TargetOption><Groups><Group><GroupName>App</GroupName><Files><File><FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath></File><File><FileName>a.c</FileName><FileType>1</FileType><FilePath>src/a.c</FilePath></File><File><FileName>b.c</FileName><FileType>1</FileType><FilePath>src/b.c</FilePath></File><File><FileName>c.c</FileName><FileType>1</FileType><FilePath>src/c.c</FilePath></File></Files></Group></Groups></Target></Targets></Project>"#,
        )
        .unwrap();

        let error = convert_project(&ConversionRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap_err();

        assert!(error.contains("无法定位"), "{error}");
        assert!(error.contains("解压层级"), "提示要能指导用户：{error}");
        // 失败后不能把半成品留在盘上。
        assert!(!output.exists(), "失败后输出目录不该存在");
    }

    /// 「CCS → Keil 必须先过严格构建验证」是业务规则不是 UI 建议：普通编译不会报告
    /// 未使用 section 里的 Error，而那些符号转到 Keil 之后仍会参与链接。原先这条
    /// 只有前端两处 if 把关，后端完全不复核——前端改一行、或者直接调 IPC，就能拿到
    /// 一个注定链接失败的工程，而用户会以为是转换工具的问题。
    #[test]
    fn refuses_to_convert_an_unvalidated_ccs_project() {
        let root = TempDir::new("e2e-unvalidated");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        // 造一个最小 CCS 工程。
        let project = root.join("ccs");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            project.join(".project"),
            "<projectDescription><name>demo</name></projectDescription>",
        )
        .unwrap();
        fs::write(
            project.join(".cproject"),
            r#"<cproject><listOptionValue value="DEVICE_CONFIGURATION_ID=Cortex M.MSPM0G3507"/></cproject>"#,
        )
        .unwrap();
        fs::write(project.join("main.c"), "int main(void){return 0;}").unwrap();

        let request = |validated: bool| ConversionRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: root.join("output").to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: validated,
        };

        // 没过验证：必须在做任何事情之前就被挡下。
        let error = convert_project(&request(false)).unwrap_err();
        assert!(error.contains("严格构建验证"), "{error}");
        assert!(!root.join("output").exists(), "被拒绝时不该留下输出目录");

        // 过了验证：这条规则不再拦它（后面因为缺 pack 而失败，是另一回事）。
        let error = convert_project(&request(true)).unwrap_err();
        assert!(
            !error.contains("严格构建验证"),
            "验证过的工程不该再被这条规则拦：{error}"
        );
    }

    #[test]
    fn refuses_nested_output_before_creating_directories_with_or_without_a_ccs_copy() {
        let root = TempDir::new("nested-output");
        let project = root.join("source");
        let copy = root.join("validated");
        for dir in [&project, &copy] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(".cproject"), "<cproject>MSPM0G3507</cproject>").unwrap();
            fs::write(dir.join(".project"), "<projectDescription/>").unwrap();
            fs::write(dir.join("main.c"), "int main(void) {return 0;}").unwrap();
        }
        for validated_project_path in [None, Some(path_text(&copy))] {
            let error = convert_project(&ConversionRequest {
                project_path: path_text(&project),
                validated_project_path,
                project_kind: Some(ProjectKind::Ccs),
                source_validated: true,
                output_path: path_text(&project.join("new/converted")),
                sdk_path: String::new(),
                pack_path: String::new(),
                sysconfig_path: String::new(),
            })
            .unwrap_err();
            assert!(error.contains("源工程内"), "{error}");
            assert!(!project.join("new").exists());
        }
        let empty = project.join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(check_output_location(&project.join(".project"), &empty).is_err());
        assert!(check_output_location(&project, &root.join("source-copy")).is_ok());
    }

    /// 「不覆盖用户已有内容」是这个工具对外承诺过的安全属性，必须有测试钉住。
    #[test]
    fn refuses_to_convert_into_a_non_empty_directory_and_leaves_nothing_behind() {
        let root = TempDir::new("e2e-non-empty-output");
        let sdk = synthetic_sdk(&root, "MSPM0G3507");
        let project = synthetic_keil_project(&root);
        let output = root.join("output");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("important.txt"), "别删我").unwrap();

        let error = convert_project(&ConversionRequest {
            project_path: project.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: sdk.to_string_lossy().into_owned(),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap_err();

        assert!(error.contains("必须为空"), "{error}");
        // 用户原有的文件一个字节都不能动。
        assert_eq!(
            fs::read_to_string(output.join("important.txt")).unwrap(),
            "别删我"
        );
        // 失败路径也不能把暂存目录留在盘上。
        let leftovers: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("ti-toolbox-"))
            .collect();
        assert!(leftovers.is_empty(), "失败后暂存目录残留：{leftovers:?}");
    }

    #[test]
    #[ignore = "需要真实 SDK 与样例工程，用 --ignored 运行，见 fixture()"]
    fn converts_the_sample_ccs_project_to_keil() {
        let output = TempDir::new("ccs-to-keil").join("output");
        let report = convert_project(&ConversionRequest {
            project_path: fixture("TI_TOOLBOX_TEST_CCS_PROJECT"),
            project_kind: None,
            sdk_path: fixture("TI_TOOLBOX_TEST_SDK"),
            pack_path: fixture("TI_TOOLBOX_TEST_PACK"),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();

        assert_eq!(report.target_kind, ProjectKind::Keil);
        assert!(report
            .generated_files
            .iter()
            .any(|path| path.ends_with(".uvprojx")));
        assert!(output.join("src/main.c").is_file());
        let uvprojx = report
            .generated_files
            .iter()
            .find(|path| path.ends_with(".uvprojx"))
            .unwrap();
        let project_xml = Element::parse(fs::File::open(output.join(uvprojx)).unwrap()).unwrap();
        let linker_input = element_text(&project_xml, "Misc").unwrap();
        assert!(linker_input.starts_with('"') && linker_input.ends_with('"'));
        let linker_path = linker_input.trim_matches('"');
        assert!(!linker_path.starts_with(r"\\?\") && !linker_path.starts_with(r"\?\"));
        assert!(linker_path.ends_with("driverlib.a"));
        fs::remove_dir_all(output.parent().unwrap()).unwrap();
    }

    #[test]
    #[ignore = "需要真实 SDK 与 DFP pack，用 --ignored 运行，见 fixture()"]
    fn ccs_to_keil_includes_sysconfig_files_generated_under_debug() {
        let root = TempDir::new("ccs-sysconfig");
        let input = root.join("input");
        let output = root.join("output");
        fs::create_dir_all(input.join("Debug/syscfg")).unwrap();
        fs::write(
            input.join(".project"),
            "<projectDescription><name>sysconfig-demo</name></projectDescription>",
        )
        .unwrap();
        fs::write(
            input.join(".cproject"),
            r#"<cproject><option superClass="compiler.DEFINE"><listOptionValue value="__MSPM0G3507__"/></option></cproject>"#,
        )
        .unwrap();
        fs::write(
            input.join("main.c"),
            "#include \"ti_msp_dl_config.h\"\nint main(void) { return 0; }",
        )
        .unwrap();
        fs::write(input.join("project.syscfg"), "// fixture").unwrap();
        fs::write(
            input.join("Debug/syscfg/ti_msp_dl_config.h"),
            r#"#if defined(__ti_version__) || defined(__TI_COMPILER_VERSION__)
#define SYSCONFIG_WEAK __attribute__((weak))
#elif defined(__IAR_SYSTEMS_ICC__)
#define SYSCONFIG_WEAK __weak
#elif defined(__GNUC__)
#define SYSCONFIG_WEAK __attribute__((weak))
#endif
void SYSCFG_DL_init(void);"#,
        )
        .unwrap();
        fs::write(
            input.join("Debug/syscfg/ti_msp_dl_config.c"),
            "void SYSCFG_DL_init(void) {}",
        )
        .unwrap();
        let sysconfig = root.join("TI Tools/sysconfig_1.28.0");
        fs::create_dir_all(&sysconfig).unwrap();
        fs::write(sysconfig.join("sysconfig_cli.bat"), "@echo off").unwrap();

        let report = convert_project(&ConversionRequest {
            project_path: input.to_string_lossy().into_owned(),
            project_kind: None,
            sdk_path: fixture("TI_TOOLBOX_TEST_SDK"),
            pack_path: fixture("TI_TOOLBOX_TEST_PACK"),
            sysconfig_path: sysconfig.to_string_lossy().into_owned(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();

        assert!(report
            .generated_files
            .iter()
            .any(|path| path.ends_with("ti_msp_dl_config.h")));
        assert!(report
            .generated_files
            .iter()
            .any(|path| path.ends_with("ti_msp_dl_config.c")));
        let uvprojx = report
            .generated_files
            .iter()
            .find(|path| path.ends_with(".uvprojx"))
            .unwrap();
        let project_xml = fs::read_to_string(output.join(uvprojx)).unwrap();
        assert!(project_xml.contains("src\\generated"));
        assert!(project_xml.contains("ti_msp_dl_config.h"));
        assert!(project_xml.contains("ti_msp_dl_config.c"));
        assert!(project_xml.contains("<RunUserProg1>1</RunUserProg1>"));

        // BeforeMake 的命令要解析出来再比对，不能对着序列化后的文本找 `&quot;`：
        // 引号是否被转义成实体是 xmltree 的实现细节，写死实体形式会让这条断言在
        // 依赖升级后无故变红——而命令本身完全正确（真机实测确认过）。
        let parsed = Element::parse(fs::File::open(output.join(uvprojx)).unwrap()).unwrap();
        let command = find_element(&parsed, "BeforeMake")
            .and_then(|node| child_text(node, "UserProg1Name"))
            .expect("BeforeMake 里没有 UserProg1Name");
        assert!(
            command.contains("sysconfig_cli.bat\" -o \"$Psrc\\generated\""),
            "{command}"
        );
        assert!(
            command.contains(".metadata\\product.json\" --compiler keil"),
            "{command}"
        );
        assert!(command.contains("$Psrc\\project.syscfg\"\""), "{command}");
        let generated_header =
            fs::read_to_string(output.join("src/generated/ti_msp_dl_config.h")).unwrap();
        assert!(generated_header.contains("defined(__ARMCC_VERSION)"));
    }

    #[test]
    #[ignore = "需要真实 SDK 与样例工程，用 --ignored 运行，见 fixture()"]
    fn converts_the_sample_keil_project_to_ccs() {
        let output = TempDir::new("keil-to-ccs").join("output");
        let report = convert_project(&ConversionRequest {
            project_path: fixture("TI_TOOLBOX_TEST_KEIL_PROJECT"),
            project_kind: None,
            sdk_path: fixture("TI_TOOLBOX_TEST_SDK"),
            pack_path: String::new(),
            sysconfig_path: String::new(),
            output_path: output.to_string_lossy().into_owned(),
            validated_project_path: None,
            source_validated: true,
        })
        .unwrap();

        assert_eq!(report.target_kind, ProjectKind::Ccs);
        assert!(report
            .generated_files
            .iter()
            .any(|path| path.ends_with(".projectspec")));
        assert!(report
            .generated_files
            .iter()
            .any(|path| path.ends_with("empty.c")));
        fs::remove_dir_all(output.parent().unwrap()).unwrap();
    }

    #[test]
    fn makes_a_separate_strict_ccs_link_target() {
        let makefile = r#"
demo.out: $(OBJS) $(GEN_CMDS)
	"tiarmclang.exe" -Wl,-m"demo.map" -Wl,--xml_link_info="demo_linkInfo.xml" -Wl,--rom_model -o "demo.out" $(ORDERED_OBJS)
"#;
        let (patched, target, artifacts) = strict_makefile(makefile).unwrap();

        assert_eq!(target, "ti-toolbox-strict-validation.out");
        assert!(patched.contains("-Wl,--unused_section_elimination=off"));
        assert!(patched.contains("ti-toolbox-strict-validation.map"));
        assert!(patched.contains("ti-toolbox-strict-validation_linkInfo.xml"));
        assert!(!patched.contains("-o \"demo.out\""));
        assert_eq!(artifacts.len(), 3);
    }

    #[test]
    fn finds_imported_ccs_project_in_new_and_ccs12_workspaces() {
        let root = TempDir::new("ccs-workspaces");
        let workspace = root.join("workspace");
        let metadata = root.join("metadata");
        let new_project = workspace.join("new-project");
        let ccs12_project = metadata.join("ccs12-project");
        fs::create_dir_all(&new_project).unwrap();
        fs::create_dir_all(&ccs12_project).unwrap();
        fs::write(new_project.join(".project"), "").unwrap();
        fs::write(ccs12_project.join(".project"), "").unwrap();

        assert_eq!(
            find_imported_ccs_project(&workspace, &metadata, "new-project").unwrap(),
            new_project
        );
        assert_eq!(
            find_imported_ccs_project(&workspace, &metadata, "ccs12-project").unwrap(),
            ccs12_project
        );
    }

    #[test]
    fn build_polling_reads_only_new_lines_and_flushes_the_tail() {
        let root = TempDir::new("keil-tail");
        let path = root.join("build.log");
        let mut emitted = String::new();
        let mut context = BuildContext {
            progress: &mut |chunk| emitted.push_str(chunk),
            cancelled: &|| false,
        };
        let mut log = KeilBuildLog::default();
        fs::write(&path, "first\nse").unwrap();
        assert!(log.poll(&path, &mut context).unwrap());
        assert!(!log.poll(&path, &mut context).unwrap());
        assert_eq!(log.text, "first\n");
        let full = "first\nsecond\nBuild Time Elapsed: 00:00:01";
        fs::write(&path, full).unwrap();
        assert!(log.poll(&path, &mut context).unwrap());
        assert!(log.finished);
        assert_eq!(log.finish(&mut context), full);
        assert_eq!(emitted, full);
    }

    #[test]
    fn build_polling_resets_after_truncation() {
        let root = TempDir::new("keil-truncate");
        let path = root.join("build.log");
        let mut context = BuildContext {
            progress: &mut |_| {},
            cancelled: &|| false,
        };
        let mut log = KeilBuildLog::default();
        fs::write(&path, "Build Time Elapsed: 00:00:01\nstale").unwrap();
        log.poll(&path, &mut context).unwrap();
        assert!(log.finished);
        fs::write(&path, "*** error").unwrap();
        log.poll(&path, &mut context).unwrap();
        assert!(!log.finished);
        assert_eq!(log.finish(&mut context), "*** error");
    }

    #[test]
    fn build_polling_shortens_log_grace_only_for_failures() {
        for code in [0, 1] {
            assert_eq!(keil_log_grace(Some(code)), Duration::from_secs(120));
        }
        for code in [2, 3, 11, 12, 15] {
            assert_eq!(keil_log_grace(Some(code)), Duration::from_secs(1));
        }
    }

    #[test]
    #[cfg(windows)]
    fn build_polling_can_cancel_after_keil_log_finishes() {
        let root = TempDir::new("keil-cancel");
        let path = root.join("build.log");
        fs::write(&path, "Build Time Elapsed: 00:00:01\n").unwrap();
        let cancelled = std::cell::Cell::new(false);
        let mut context = BuildContext {
            progress: &mut |_| cancelled.set(true),
            cancelled: &|| cancelled.get(),
        };
        let child = console_command(system32("ping.exe"))
            .args(["-n", "15", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let error = monitor_keil_build(child, &path, &mut context).unwrap_err();
        assert_eq!(error, BUILD_CANCELLED);
    }

    /// 日志里的汇总行是判定 Keil 构建成败的一半依据（另一半是 UV4 的退出码，
    /// 见 [`validate_keil_build`]）。汇总行本身覆盖不到「压根没构建起来」的情况——
    /// 最后一条断言钉的就是这个：没有汇总行时必须判失败，而不是含糊地放过。
    #[test]
    fn reads_the_keil_error_count_from_its_build_log() {
        assert!(keil_log_succeeded(
            r#"".\Objects\demo.axf" - 0 Error(s), 0 Warning(s).
Build Time Elapsed: 00:00:01"#
        ));
        assert!(!keil_log_succeeded(
            r#"Error: L6218E: Undefined symbol TrackN.
".\Objects\demo.axf" - 1 Error(s), 0 Warning(s).
Build Time Elapsed: 00:00:01"#
        ));
        assert!(!keil_log_succeeded(
            "*** Cannot open project file demo.uvprojx\nBuild Time Elapsed: 00:00:00"
        ));
        assert!(!keil_log_succeeded(""));
    }

    #[test]
    fn accepts_ccs_and_keil_install_roots() {
        let root = TempDir::new("toolchains");
        let ccs = root.join("ccs");
        let theia = ccs.join("theia");
        let ccs12 = root.join("ccs12");
        let keil = root.join("Keil_v5");
        fs::create_dir_all(ccs.join("eclipse")).unwrap();
        fs::create_dir_all(&theia).unwrap();
        fs::create_dir_all(ccs12.join("ccs/eclipse")).unwrap();
        fs::create_dir_all(keil.join("UV4")).unwrap();
        fs::write(ccs.join("eclipse/ccs-serverc.exe"), "fixture").unwrap();
        fs::write(ccs12.join("ccs/eclipse/eclipsec.exe"), "fixture").unwrap();
        fs::write(keil.join("UV4/UV4.exe"), "fixture").unwrap();

        // 新版 CCS 装完之后用户在界面上选中的通常是 `ccs/theia`，而 server 在同级的
        // `ccs/eclipse` 里——这条 `../eclipse/...` 的特例路径必须在 0 级搜索下就命中。
        // 返回值里会原样留着 `..`（不做 canonicalize：Windows 上那会带出 `\\?\` 前缀，
        // 反而更难读），所以这里比较解析后的真实路径。
        assert_eq!(
            locate_ccs_server(&theia, 0)
                .unwrap()
                .canonicalize()
                .unwrap(),
            ccs.join("eclipse/ccs-serverc.exe").canonicalize().unwrap()
        );
        assert_eq!(locate_uv4(&keil, 1).unwrap(), keil.join("UV4/UV4.exe"));

        let legacy = locate_ccs_server(&ccs12, 2).unwrap();
        assert_eq!(legacy, ccs12.join("ccs/eclipse/eclipsec.exe"));
        assert_eq!(
            ccs_application(&legacy, "buildProject"),
            "com.ti.ccstudio.apps.buildProject"
        );
        assert_eq!(
            ccs_application(&ccs.join("eclipse/ccs-serverc.exe"), "buildProject"),
            "com.ti.ccs.apps.buildProject"
        );
    }

    #[test]
    fn searches_tool_directories_only_to_the_selected_depth() {
        let root = TempDir::new("nested-toolchain");
        let nested = root.join("one/two/three");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("UV4.exe"), "fixture").unwrap();

        assert!(locate_uv4(&root, 0).is_err());
        assert!(locate_uv4(&root, 2).is_err());
        assert_eq!(locate_uv4(&root, 3).unwrap(), nested.join("UV4.exe"));
    }

    /// 层级上限是 `C:\Program Files` 这类目录上不退化成全盘扫描的唯一保障，
    /// 而它由前端传入，所以每个入口都要挡一道。这里只钉住守卫本身的边界。
    #[test]
    fn rejects_out_of_range_search_depths() {
        for depth in 0..=MAX_SEARCH_DEPTH {
            assert!(check_search_depth(depth).is_ok(), "{depth} 应当被接受");
        }
        assert!(check_search_depth(MAX_SEARCH_DEPTH + 1).is_err());
        assert!(check_search_depth(u8::MAX).is_err());
    }

    #[test]
    fn reports_an_unreadable_tool_search_root() {
        let root = TempDir::new("missing-tool-root");
        let missing = root.join("not-created");
        assert!(find_tool_bounded(&missing, &["UV4.exe"], 2).is_err());
    }

    #[test]
    fn long_spi_project_fits_ccs_linker_paths() {
        let dir = validation_dir();
        let base = Path::new(r"C:\Users\tester\AppData\Local\Temp\ti4-abcdef\scratch\ccs")
            .join(dir.file_name().unwrap());
        for suffix in ["ticlang", "keil_ccs"] {
            let project = format!(
                "spi_controller_repeated_fifo_dma_interrupts_LP_MSPM0G3507_nortos_{suffix}"
            );
            for location in [CCS_METADATA, CCS_WORKSPACE] {
                for extension in [".out", "_linkInfo.xml"] {
                    let path = base
                        .join(location)
                        .join(&project)
                        .join("Debug")
                        .join(format!("{project}{extension}"));
                    assert!(
                        path.to_string_lossy().encode_utf16().count() < 260,
                        "{}",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn only_cleans_its_own_validation_directory() {
        assert!(is_validation_dir(Path::new(
            "ti-toolbox-ccs-validation-1797857451319285700"
        )));
        assert!(!is_validation_dir(Path::new("tt-ccs-personal")));
        assert!(!is_validation_dir(Path::new(
            "tt-ccs-0123456789abcdef-more"
        )));
        let validation = validation_dir();
        fs::create_dir_all(&validation).unwrap();
        fs::write(validation.join("fixture"), "test").unwrap();
        cleanup_validation_copy(&validation).unwrap();
        assert!(!validation.exists());

        let unrelated = TempDir::new("unrelated");
        assert!(cleanup_validation_copy(&unrelated).is_err());
        let nested = unrelated.join(validation.file_name().unwrap());
        fs::create_dir(&nested).unwrap();
        assert!(cleanup_validation_copy(&nested).is_err());
        assert!(nested.exists());
    }

    /// 前端靠「错误信息等于 BUILD_CANCELLED」把取消和真正的构建失败区分开，
    /// 而取消可能发生在任何一层。中间层给错误加前缀时必须放过这一条，
    /// 否则用户点了取消，界面上弹出来的是一句「CCS 调用失败」。
    ///
    /// 这个性质现在由类型保证：`prefixed` 对 `Cancelled` 是空操作，
    /// 不再依赖每个调用点都记得写那句 `if error == BUILD_CANCELLED`。
    #[test]
    fn keeps_the_cancellation_message_intact_through_the_layers() {
        // 取消加不上前缀，加几层都一样。
        assert_eq!(
            BuildError::Cancelled
                .prefixed("CCS 调用失败")
                .prefixed("构建验证失败")
                .into_message(),
            BUILD_CANCELLED
        );
        // 真正的失败该加还是要加。
        assert_eq!(
            BuildError::from("拒绝访问".to_string())
                .prefixed("CCS 严格链接失败")
                .into_message(),
            "CCS 严格链接失败：拒绝访问"
        );
        // 从下层的 Result<_, String> 接上来时，那个约定字符串仍要被认成取消——
        // 底层还有若干函数（locate_tool、inspect_project 等）返回纯 String。
        assert_eq!(
            BuildError::from(BUILD_CANCELLED.to_string()),
            BuildError::Cancelled
        );

        let cancelled = || true;
        let mut sink = |_: &str| {};
        let context = BuildContext {
            progress: &mut sink,
            cancelled: &cancelled,
        };
        assert_eq!(context.bail_if_cancelled().unwrap_err(), BUILD_CANCELLED);
    }

    /// 取消的实际效果是「子进程被杀掉」，不只是返回一个错误——原先没有这条路径时，
    /// 用户唯一的出路是去任务管理器里结束 eclipsec.exe。
    #[test]
    #[cfg(windows)]
    fn cancelling_kills_the_running_child_process() {
        let cancelled = || true;
        let mut sink = |_: &str| {};
        let mut context = BuildContext {
            progress: &mut sink,
            cancelled: &cancelled,
        };
        // ping 会跑差不多一分钟；测试若在秒级返回，就说明它确实是被杀掉的而不是跑完的。
        // 走 console_command 跑测试时也不会弹出黑框。
        let mut command = console_command(system32("cmd.exe"));
        command.args(["/c", "ping", "-n", "60", "127.0.0.1"]);
        let started = Instant::now();
        let Err(error) = run_streaming_command(&mut command, &mut context) else {
            panic!("取消之后不该返回构建结果");
        };
        assert_eq!(error, BUILD_CANCELLED);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "子进程没有被真正结束"
        );
    }

    /// 取消时必须连带结束**孙进程**。
    ///
    /// 这里拉起的都是「壳」：eclipsec 派生 armcl.exe，gmake 派生一串编译器进程。
    /// `Child::kill` 在 Windows 上是 TerminateProcess，只结束壳本身——编译器还活着、
    /// 还占着 CCS 临时验证目录里的文件，随后 ScopedDir::drop
    /// 的 remove_dir_all 会静默失败，残留要等 24 小时后才被扫掉。
    #[test]
    #[cfg(windows)]
    fn cancelling_kills_the_whole_process_tree() {
        // 直接测 kill_process_tree 本身，不绕 run_streaming_command：后者的退出时机
        // 取决于管道 EOF，而 cmd 把 ping 的输出重定向到文件之后管道立刻就空了，
        // 会在取消生效之前就正常返回，测不到想测的东西。
        //
        // cmd 把 ping 的输出重定向进 marker，ping 跑一分钟期间这个文件一直被占用。
        // 用「文件能不能删掉」当探针：孙进程活着就删不掉，被连带杀掉之后才能删。
        let dir = TempDir::new("kill-tree");
        let marker = dir.join("grandchild.txt");
        let marker_arg = marker.to_string_lossy().into_owned();

        // `>` 重定向必须由 cmd 自己解析，所以整条命令要作为**原始命令行**交过去。
        // 用 `.args(["/c", "ping ... > \"路径\""])` 不行：Rust 会按 Windows 规则给这个
        // 参数加引号转义，cmd 拿到的是一个被引号包住的整体，重定向失效、直接退出码 1
        // ——文件根本不会被创建，探测循环只能空等到超时（这个坑实测踩过）。
        let mut command = console_command(system32("cmd.exe"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.raw_arg(format!("/c ping -n 60 127.0.0.1 > \"{marker_arg}\""));
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        // 必须等孙进程真正起来并占住探针文件再动手，否则杀得太快、文件还不存在，
        // 这条测试会「通过」得毫无意义——第一版就是这么写的，注入回归也照样绿。
        //
        // 探测只能用**只读**方式：拿 remove_file 去试探会在文件刚建好、还没被锁住的
        // 那一瞬间真的把它删掉，之后 ping 一直写向一个已被删除的句柄，文件再也不出现，
        // 循环就永远等不到「就绪」。用「以独占方式打开」来判断是否被占用。
        let locked = |path: &Path| {
            path.exists()
                && fs::OpenOptions::new()
                    .write(true)
                    .truncate(false)
                    .open(path)
                    .is_err()
        };
        let mut ready = false;
        for _ in 0..200 {
            if locked(&marker) {
                ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if !ready {
            kill_process_tree(&mut child);
            panic!("孙进程没跑起来占住文件，这条测试就没有意义");
        }

        kill_process_tree(&mut child);

        // 删得掉就说明没有进程再占着它，即孙进程确实被连带结束了。
        let mut removable = false;
        for _ in 0..40 {
            if fs::remove_file(&marker).is_ok() {
                removable = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(
            removable,
            "孙进程仍占着 {}，说明只杀了壳进程",
            marker.display()
        );
    }
}
