//! 跨 Tauri IPC 传输的数据结构。
//!
//! 这些类型的字段名就是前后端的契约：serde 的 camelCase 重命名一旦漂移，前端读到的
//! 就是 undefined，而且不会有任何编译期或运行期报错。tests/public_api.rs 从 crate
//! 外部按公共 API 断言键集，专门守这一层。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectKind {
    Ccs,
    Keil,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInfo {
    pub sdk_version: String,
    pub pack_name: String,
    pub pack_version: String,
    pub devices: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectFile {
    pub path: String,
    pub group: String,
    pub file_type: String,
    /// 在源工程里被显式排除出构建（Keil 的 `<IncludeInBuild>0`、CCS 的 `excluding`）。
    ///
    /// 互斥实现（lcd_st7789.c / lcd_ili9341.c 这种）靠它区分，两边一起进构建会重复定义。
    /// 文件仍然复制过去，只是在目标工程里同样标成不参与构建。
    #[serde(default)]
    pub excluded: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInspection {
    pub kind: ProjectKind,
    pub target_kind: ProjectKind,
    pub name: String,
    pub device: String,
    pub files: Vec<ProjectFile>,
    pub include_paths: Vec<String>,
    pub defines: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionRequest {
    /// 用户选择的原工程，始终用于检查输出位置。
    pub project_path: String,
    /// CCS 临时验证通过时，从副本读取已验证的源码及构建产物。
    pub validated_project_path: Option<String>,
    #[serde(default)]
    pub project_kind: Option<ProjectKind>,
    pub sdk_path: String,
    pub pack_path: String,
    pub sysconfig_path: String,
    pub output_path: String,
    /// 源工程是否已经通过真实工具链的构建验证。
    ///
    /// 「CCS → Keil 必须先过严格构建验证」是业务规则不是 UI 建议：普通编译不会报告
    /// 未使用 section 里的 Error，而那些符号转到 Keil 之后仍会参与链接。原先这条
    /// 只有前端两处 if 把关，后端完全不复核——前端改一行、或者有人直接调 IPC，
    /// 就能绕过去拿到一个注定链接失败的工程。
    ///
    /// 默认 false：老的调用方（以及漏传这个字段的请求）会被挡下而不是放行，
    /// 失败方向要安全。
    #[serde(default)]
    pub source_validated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionReport {
    pub source_kind: ProjectKind,
    pub target_kind: ProjectKind,
    pub device: String,
    pub output_path: String,
    pub generated_files: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildValidationReport {
    pub success: bool,
    pub summary: String,
    pub log: String,
    pub log_path: Option<String>,
    pub validated_project_path: Option<String>,
    pub cleanup_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentRequest {
    pub project_path: String,
    #[serde(default)]
    pub project_kind: Option<ProjectKind>,
    pub sdk_path: String,
    pub pack_path: String,
    pub ccs_path: String,
    pub keil_path: String,
    pub sysconfig_path: String,
    pub search_depth: u8,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentDiscovery {
    pub project_kind: ProjectKind,
    pub device: String,
    pub sdk_path: Option<String>,
    pub sdk_version: Option<String>,
    pub pack_path: Option<String>,
    pub pack_name: Option<String>,
    pub pack_version: Option<String>,
    pub pack_installed: bool,
    pub pack_download_url: Option<String>,
    pub ccs_path: Option<String>,
    pub ccs_executable: Option<String>,
    pub keil_path: Option<String>,
    pub keil_executable: Option<String>,
    pub sysconfig_path: Option<String>,
    pub sysconfig_executable: Option<String>,
    /// 默认位置下发现的全部 CCS 安装，供界面做下拉切换。
    ///
    /// 自动检测本身是「先找到先用」、不按版本挑最新——CCS 12 建的工程通常还得用
    /// CCS 12 打开，替用户猜「最新的就是对的」反而更容易错。既然扫的时候已经把
    /// 它们都找出来了，就一并回传让用户自己选，比只丢一句警告有用。
    pub ccs_installations: Vec<CcsInstallation>,
    pub warnings: Vec<String>,
}

/// 一套被识别出来的 CCS 安装。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CcsInstallation {
    /// 安装根目录，选中后直接填进「CCS 安装目录」输入框。
    pub path: String,
    /// 目录名，例如 `ccs1281`、`ccs2100`，用作下拉项的显示文本。
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeilEnvironmentRequest {
    pub sdk_path: String,
    pub keil_path: String,
    pub sysconfig_path: String,
    pub search_depth: u8,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeilEnvironmentDiscovery {
    pub sdk_path: Option<String>,
    pub sdk_version: Option<String>,
    pub keil_path: Option<String>,
    pub keil_executable: Option<String>,
    pub sysconfig_path: Option<String>,
    pub sysconfig_executable: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeilSysConfigRequest {
    pub sdk_path: String,
    pub keil_path: String,
    pub sysconfig_path: String,
    pub search_depth: u8,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeilSysConfigResult {
    pub changed: bool,
    pub slot: u8,
    pub title: String,
    pub executable: String,
    pub working_directory: String,
    pub arguments: String,
    pub updated_files: Vec<String>,
    pub backup_files: Vec<String>,
}
