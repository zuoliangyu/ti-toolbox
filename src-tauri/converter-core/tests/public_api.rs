//! 从 crate 外部按公共 API 调用的回归测试。
//!
//! lib.rs 里的 `mod tests` 用的是 `use super::*`，看到的是私有视角，因此
//! 无法发现「某个类型不再 pub」「serde 字段名改了」这类只在跨 crate 边界才显现的问题。
//! 前端通过 Tauri IPC 收发的正是这些类型，字段名一旦漂移就是静默的运行时 bug。

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use ti_toolbox_core::{
    cleanup_validation_copy, detect_project, inspect_project, BuildValidationReport,
    CcsInstallation, ConversionReport, ConversionRequest, EnvironmentDiscovery, EnvironmentRequest,
    KeilEnvironmentDiscovery, KeilEnvironmentRequest, KeilSysConfigRequest, KeilSysConfigResult,
    ProjectFile, ProjectInspection, ProjectKind, ResourceInfo,
};

fn temp_dir(name: &str) -> PathBuf {
    let id = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ti-toolbox-it-{name}-{id}"));
    fs::create_dir_all(&path).unwrap();
    path
}

/// serde_json 的 `Value` 用 BTreeMap 存对象，键序总是字典序而非声明序，
/// 而 JSON 对象的键序对前端也没有意义，所以这里只比较集合。
fn assert_keys(value: &serde_json::Value, expected: &[&str]) {
    let mut actual: Vec<String> = value
        .as_object()
        .expect("应当序列化成 JSON 对象")
        .keys()
        .cloned()
        .collect();
    let mut expected: Vec<String> = expected.iter().map(|key| (*key).to_owned()).collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
}

// ---------------------------------------------------------------------------
// 出站契约：Rust -> 前端
// ---------------------------------------------------------------------------

#[test]
fn project_kind_serializes_to_the_lowercase_names_the_frontend_compares_against() {
    // main.ts 里是 `inspection.targetKind === "ccs"` 这样的字面量比较。
    assert_eq!(
        serde_json::to_value(ProjectKind::Ccs).unwrap(),
        serde_json::json!("ccs")
    );
    assert_eq!(
        serde_json::to_value(ProjectKind::Keil).unwrap(),
        serde_json::json!("keil")
    );
}

#[test]
fn project_inspection_serializes_with_camel_case_keys() {
    let inspection = ProjectInspection {
        kind: ProjectKind::Ccs,
        target_kind: ProjectKind::Keil,
        name: "demo".into(),
        device: "MSPM0G3507".into(),
        files: vec![ProjectFile {
            path: "main.c".into(),
            group: "App".into(),
            file_type: "1".into(),
            excluded: false,
        }],
        include_paths: vec!["include".into()],
        defines: vec!["__MSPM0G3507__".into()],
        warnings: vec![],
    };
    let json = serde_json::to_value(&inspection).unwrap();
    assert_keys(
        &json,
        &[
            "kind",
            "targetKind",
            "name",
            "device",
            "files",
            "includePaths",
            "defines",
            "warnings",
        ],
    );
    assert_keys(
        &json["files"][0],
        &["path", "group", "fileType", "excluded"],
    );
}

#[test]
fn conversion_report_serializes_with_camel_case_keys() {
    let report = ConversionReport {
        source_kind: ProjectKind::Ccs,
        target_kind: ProjectKind::Keil,
        device: "MSPM0G3507".into(),
        output_path: r"C:\out".into(),
        generated_files: vec!["demo.uvprojx".into()],
        warnings: vec![],
    };
    assert_keys(
        &serde_json::to_value(&report).unwrap(),
        &[
            "sourceKind",
            "targetKind",
            "device",
            "outputPath",
            "generatedFiles",
            "warnings",
        ],
    );
}

#[test]
fn build_validation_report_serializes_with_camel_case_keys() {
    let report = BuildValidationReport {
        success: true,
        summary: "ok".into(),
        log: String::new(),
        log_path: None,
        validated_project_path: None,
        cleanup_path: Some(r"C:\temp\x".into()),
    };
    assert_keys(
        &serde_json::to_value(&report).unwrap(),
        &[
            "success",
            "summary",
            "log",
            "logPath",
            "validatedProjectPath",
            "cleanupPath",
        ],
    );
}

#[test]
fn environment_discovery_serializes_with_camel_case_keys() {
    let discovery = EnvironmentDiscovery {
        project_kind: ProjectKind::Ccs,
        device: String::new(),
        sdk_path: None,
        sdk_version: None,
        pack_path: None,
        pack_name: None,
        pack_version: None,
        pack_installed: false,
        pack_download_url: None,
        ccs_path: None,
        ccs_executable: None,
        keil_path: None,
        keil_executable: None,
        sysconfig_path: None,
        sysconfig_executable: None,
        ccs_installations: vec![CcsInstallation {
            path: r"D:\ti\ccs2100".into(),
            name: "ccs2100".into(),
        }],
        warnings: vec![],
    };
    let json = serde_json::to_value(&discovery).unwrap();
    assert_keys(
        &json,
        &[
            "projectKind",
            "device",
            "sdkPath",
            "sdkVersion",
            "packPath",
            "packName",
            "packVersion",
            "packInstalled",
            "packDownloadUrl",
            "ccsPath",
            "ccsExecutable",
            "keilPath",
            "keilExecutable",
            "sysconfigPath",
            "sysconfigExecutable",
            "ccsInstallations",
            "warnings",
        ],
    );
    // 前端拿 path 填输入框、拿 name 当下拉项文本，两个字段名都不能漂。
    assert_keys(&json["ccsInstallations"][0], &["path", "name"]);
}

#[test]
fn keil_environment_and_sysconfig_results_serialize_with_camel_case_keys() {
    let discovery = KeilEnvironmentDiscovery {
        sdk_path: None,
        sdk_version: None,
        keil_path: None,
        keil_executable: None,
        sysconfig_path: None,
        sysconfig_executable: None,
        warnings: vec![],
    };
    assert_keys(
        &serde_json::to_value(&discovery).unwrap(),
        &[
            "sdkPath",
            "sdkVersion",
            "keilPath",
            "keilExecutable",
            "sysconfigPath",
            "sysconfigExecutable",
            "warnings",
        ],
    );

    let result = KeilSysConfigResult {
        changed: true,
        slot: 1,
        title: "TI工具箱 SysConfig".into(),
        executable: r"C:\ti\sysconfig\sysconfig_gui.bat".into(),
        working_directory: String::new(),
        arguments: String::new(),
        updated_files: vec![],
        backup_files: vec![],
    };
    assert_keys(
        &serde_json::to_value(&result).unwrap(),
        &[
            "changed",
            "slot",
            "title",
            "executable",
            "workingDirectory",
            "arguments",
            "updatedFiles",
            "backupFiles",
        ],
    );

    let info = ResourceInfo {
        sdk_version: "2.10.00.04".into(),
        pack_name: "MSPM0G1X0X_G3X0X_DFP".into(),
        pack_version: "1.3.1".into(),
        devices: vec![],
    };
    assert_keys(
        &serde_json::to_value(&info).unwrap(),
        &["sdkVersion", "packName", "packVersion", "devices"],
    );
}

// ---------------------------------------------------------------------------
// 入站契约：前端 -> Rust
// ---------------------------------------------------------------------------

#[test]
fn requests_deserialize_from_the_camel_case_payloads_the_frontend_sends() {
    let request: ConversionRequest = serde_json::from_value(serde_json::json!({
        "projectPath": r"C:\in",
        "projectKind": "keil",
        "sdkPath": r"C:\ti\sdk",
        "packPath": "",
        "sysconfigPath": "",
        "outputPath": r"C:\out",
    }))
    .unwrap();
    assert_eq!(request.project_path, r"C:\in");
    assert_eq!(request.project_kind, Some(ProjectKind::Keil));
    assert_eq!(request.output_path, r"C:\out");
    assert_eq!(request.validated_project_path, None);

    let verified: ConversionRequest = serde_json::from_value(serde_json::json!({
        "projectPath": r"C:\original",
        "validatedProjectPath": r"C:\validated",
        "projectKind": "ccs",
        "sourceValidated": true,
        "sdkPath": r"C:\ti\sdk",
        "packPath": "",
        "sysconfigPath": "",
        "outputPath": r"C:\out",
    }))
    .unwrap();
    assert_eq!(verified.project_path, r"C:\original");
    assert_eq!(
        verified.validated_project_path.as_deref(),
        Some(r"C:\validated")
    );

    let request: EnvironmentRequest = serde_json::from_value(serde_json::json!({
        "projectPath": "",
        "projectKind": "ccs",
        "sdkPath": "",
        "packPath": "",
        "ccsPath": "",
        "keilPath": "",
        "sysconfigPath": "",
        "searchDepth": 2,
    }))
    .unwrap();
    assert_eq!(request.project_kind, Some(ProjectKind::Ccs));
    assert_eq!(request.search_depth, 2);

    let request: KeilEnvironmentRequest = serde_json::from_value(serde_json::json!({
        "sdkPath": "",
        "keilPath": "",
        "sysconfigPath": "",
        "searchDepth": 3,
    }))
    .unwrap();
    assert_eq!(request.search_depth, 3);

    let request: KeilSysConfigRequest = serde_json::from_value(serde_json::json!({
        "sdkPath": r"C:\ti\sdk",
        "keilPath": r"C:\Keil_v5",
        "sysconfigPath": r"C:\ti\sysconfig",
        "searchDepth": 1,
    }))
    .unwrap();
    assert_eq!(request.keil_path, r"C:\Keil_v5");
}

#[test]
fn requests_reject_snake_case_payloads() {
    // 反向断言：如果哪天有人去掉了 rename_all，上面那组测试仍会通过
    // （serde 默认也接受 snake_case 之外的原名），这条才能真正钉住契约。
    let result: Result<ConversionRequest, _> = serde_json::from_value(serde_json::json!({
        "project_path": r"C:\in",
        "sdk_path": "",
        "pack_path": "",
        "sysconfig_path": "",
        "output_path": r"C:\out",
    }));
    assert!(result.is_err(), "snake_case 负载不应当被接受");
}

// ---------------------------------------------------------------------------
// 公共函数在 crate 外部可达且行为正确
// ---------------------------------------------------------------------------

#[test]
fn detect_and_inspect_are_reachable_from_outside_the_crate() {
    let root = temp_dir("detect");
    fs::write(
        root.join(".project"),
        "<projectDescription><name>demo</name></projectDescription>",
    )
    .unwrap();
    fs::write(
        root.join(".cproject"),
        r#"<cproject><option superClass="compiler.DEFINE"><listOptionValue value="__MSPM0G3507__"/></option></cproject>"#,
    )
    .unwrap();
    fs::write(root.join("main.c"), "int main(void) { return 0; }").unwrap();

    assert_eq!(detect_project(&root).unwrap(), ProjectKind::Ccs);

    let inspection = inspect_project(&root).unwrap();
    assert_eq!(inspection.kind, ProjectKind::Ccs);
    assert_eq!(inspection.target_kind, ProjectKind::Keil);
    assert_eq!(inspection.name, "demo");

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cleanup_validation_copy_refuses_directories_it_did_not_create() {
    let root = temp_dir("not-ours");
    let keeper = root.join("keep.txt");
    fs::write(&keeper, "important").unwrap();

    assert!(
        cleanup_validation_copy(&root).is_err(),
        "不符合验证目录命名规则的目录不应当被删除"
    );
    assert!(keeper.is_file(), "误删了不属于本工具的目录");

    fs::remove_dir_all(root).unwrap();
}
