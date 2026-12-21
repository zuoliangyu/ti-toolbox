//! 真实工具链回归。仅在显式指定 --ignored 时运行，环境变量见 CONTRIBUTING.md。
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use ti_toolbox_core::{
    cleanup_validation_copy, convert_project, validate_project_build_with_progress,
    BuildValidationReport, ConversionRequest, ProjectKind,
};

fn setting(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("未设置 {name}，请查看 CONTRIBUTING.md"))
}

struct Build(BuildValidationReport);

impl Drop for Build {
    fn drop(&mut self) {
        if let Some(dir) = &self.0.cleanup_path {
            if let Err(error) = cleanup_validation_copy(Path::new(dir)) {
                eprintln!("{error}");
            }
        }
    }
}

fn build(project: &Path, kind: ProjectKind, output: &Path, label: &str) -> Build {
    let mut log = String::new();
    let result = validate_project_build_with_progress(
        project,
        Some(kind),
        Path::new(&setting("TI_TOOLBOX_TEST_CCS")),
        Path::new(&setting("TI_TOOLBOX_TEST_KEIL")),
        false,
        2,
        |chunk| log.push_str(chunk),
        || false,
    );
    let file = output.join(format!("{label}.log"));
    fs::write(&file, log).unwrap();
    let result = Build(result.unwrap_or_else(|e| panic!("{label}：{e}，见 {}", file.display())));
    assert!(
        result.0.success,
        "{}，见 {}",
        result.0.summary,
        file.display()
    );
    if kind == ProjectKind::Ccs {
        let verified = result
            .0
            .validated_project_path
            .as_ref()
            .expect("未返回严格验证副本");
        let binary = fs::read_dir(Path::new(verified).join("Debug"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p.extension().is_some_and(|ext| ext == "out"))
            .expect("CCS 没有生成 .out");
        fs::copy(binary, output.join(format!("{label}.out"))).unwrap();
    }
    result
}

fn verify(id: &str, sample: &str) {
    let sdk = setting("TI_TOOLBOX_TEST_SDK");
    let output = PathBuf::from(setting("TI_TOOLBOX_TEST_OUTPUT")).join(id);
    fs::create_dir(&output).expect("请提供已存在的输出根目录，每个样例的子目录必须尚未创建");
    let original = Path::new(&sdk)
        .join("examples/nortos/LP_MSPM0G3507")
        .join(sample);
    // 两个方向从各自的 SDK 样例出发。原始 Keil 工程只读，UV4 只构建转换产物。
    let input = output.join("input");
    for dir in ["", "ticlang", "keil"] {
        fs::create_dir(input.join(dir)).unwrap();
        for entry in fs::read_dir(original.join(dir)).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                fs::copy(entry.path(), input.join(dir).join(entry.file_name())).unwrap();
            }
        }
    }
    let ccs = input.join("ticlang");
    let source = build(&ccs, ProjectKind::Ccs, &output, "ccs-source");
    let request = ConversionRequest {
        project_path: ccs.to_string_lossy().into_owned(),
        project_kind: Some(ProjectKind::Ccs),
        validated_project_path: source.0.validated_project_path.clone(),
        source_validated: true,
        sdk_path: sdk,
        pack_path: setting("TI_TOOLBOX_TEST_PACK"),
        sysconfig_path: setting("TI_TOOLBOX_TEST_SYSCONFIG"),
        output_path: output.join("to-keil").to_string_lossy().into_owned(),
    };
    let keil = convert_project(&request).unwrap();
    assert_eq!(keil.target_kind, ProjectKind::Keil);
    drop(source);
    build(
        Path::new(&keil.output_path),
        keil.target_kind,
        &output,
        "keil-target",
    );

    let ccs = convert_project(&ConversionRequest {
        project_path: input.join("keil").to_string_lossy().into_owned(),
        project_kind: Some(ProjectKind::Keil),
        validated_project_path: None,
        source_validated: false,
        output_path: output.join("to-ccs").to_string_lossy().into_owned(),
        ..request
    })
    .unwrap();
    assert_eq!(ccs.target_kind, ProjectKind::Ccs);
    build(
        Path::new(&ccs.output_path),
        ccs.target_kind,
        &output,
        "ccs-target",
    );
}

#[test]
#[ignore = "需要 MSPM0 SDK、CCS、Keil、DFP 和 SysConfig"]
fn spi_dma_long_name() {
    verify(
        "spi",
        "driverlib/spi_controller_repeated_fifo_dma_interrupts",
    );
}

#[test]
#[ignore = "需要 MSPM0 SDK、CCS、Keil、DFP 和 SysConfig"]
fn can_i2c_bridge() {
    verify("can", "msp_subsystems/can_to_i2c_controller_bridge");
}

#[test]
#[ignore = "需要 MSPM0 SDK、CCS、Keil、DFP 和 SysConfig"]
fn high_gain_adc() {
    verify("adc", "msp_subsystems/High_Gain_Self_Compensating_ADC");
}

#[test]
#[ignore = "需要 MSPM0 SDK、CCS、Keil、DFP 和 SysConfig"]
fn iqmath_mathacl() {
    verify("iq", "iqmath/iqmath_mathacl_ops_test");
}
