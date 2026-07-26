import { describe, expect, it } from "vitest";

import {
  BUILD_CANCELLED,
  conversionCaption,
  environmentReady,
  errorMessage,
  isCancellation,
  keilSetupReady,
  kindLabel,
  missingRequirements,
  isValidated,
  sourceToolAvailable,
  type ConversionState,
  type EnvironmentFacts,
} from "./rules";

/** 一套齐备的 CCS 环境，各条用例在它基础上改一两个字段。 */
function ccsEnvironment(overrides: Partial<EnvironmentFacts> = {}): EnvironmentFacts {
  return {
    projectKind: "ccs",
    sdkPath: "D:\\ti\\mspm0_sdk_2_10_00_04",
    packPath: "D:\\Keil_v5\\ARM\\Packs\\TexasInstruments\\MSPM0G1X0X_G3X0X_DFP\\1.3.1",
    ccsExecutable: "D:\\ti\\ccs2100\\ccs\\eclipse\\ccs-serverc.exe",
    keilExecutable: "D:\\Keil_v5\\UV4\\UV4.exe",
    ...overrides,
  };
}

/** 一个「万事俱备、已通过验证」的 CCS → Keil 状态。 */
function readyCcsState(overrides: Partial<ConversionState> = {}): ConversionState {
  return {
    inspection: { kind: "ccs" },
    environment: ccsEnvironment(),
    projectPath: "D:\\projects\\demo",
    validatedPath: "D:\\projects\\demo",
    validationFailed: false,
    outputPath: "D:\\out",
    ...overrides,
  };
}

describe("environmentReady", () => {
  it("CCS → Keil 需要 SDK、Pack 和 CCS 三者齐备", () => {
    expect(environmentReady(ccsEnvironment())).toBe(true);
    expect(environmentReady(ccsEnvironment({ sdkPath: null }))).toBe(false);
    expect(environmentReady(ccsEnvironment({ packPath: null }))).toBe(false);
    // CCS 是严格构建验证的前提，缺了就不算就绪。
    expect(environmentReady(ccsEnvironment({ ccsExecutable: null }))).toBe(false);
  });

  it("Keil → CCS 只要有 SDK", () => {
    const keil = ccsEnvironment({ projectKind: "keil", packPath: null, ccsExecutable: null });
    expect(environmentReady(keil)).toBe(true);
    expect(environmentReady({ ...keil, sdkPath: null })).toBe(false);
  });

  it("没有环境信息时不算就绪", () => {
    expect(environmentReady(null)).toBe(false);
  });
});

describe("missingRequirements", () => {
  it("齐备且已验证时没有缺项", () => {
    expect(missingRequirements(readyCcsState())).toEqual([]);
  });

  it("CCS 工程没过严格验证就不能转换", () => {
    const missing = missingRequirements(readyCcsState({ validatedPath: "" }));
    expect(missing).toContain("CCS 严格构建验证");
  });

  it("验证过的是另一个工程时同样拦下——换了工程验证就失效了", () => {
    const missing = missingRequirements(
      readyCcsState({ validatedPath: "D:\\projects\\另一个工程" }),
    );
    expect(missing).toContain("CCS 严格构建验证");
  });

  it("验证失败时要求先修错误，而不是再提示去验证", () => {
    const missing = missingRequirements(
      readyCcsState({ validatedPath: "", validationFailed: true }),
    );
    expect(missing).toContain("修复严格构建 Error");
    expect(missing).not.toContain("CCS 严格构建验证");
  });

  it("Keil → CCS 不强制验证，只在缺输出目录时拦", () => {
    const keilState = readyCcsState({
      inspection: { kind: "keil" },
      environment: ccsEnvironment({ projectKind: "keil", packPath: null, ccsExecutable: null }),
      validatedPath: "",
    });
    expect(missingRequirements(keilState)).toEqual([]);
    expect(missingRequirements({ ...keilState, outputPath: "" })).toEqual(["输出目录"]);
  });

  it("Keil → CCS 验证失败时的提示措辞不同", () => {
    const missing = missingRequirements(
      readyCcsState({
        inspection: { kind: "keil" },
        environment: ccsEnvironment({ projectKind: "keil" }),
        validatedPath: "",
        validationFailed: true,
      }),
    );
    expect(missing).toContain("修复构建错误");
  });

  it("还没解析工程时只提示选工程", () => {
    const missing = missingRequirements(
      readyCcsState({ inspection: null, environment: null, projectPath: "", validatedPath: "" }),
    );
    expect(missing[0]).toBe("源工程");
    // 工程都还没选，不该一股脑把 SDK/Pack/CCS 全列出来吓人。
    expect(missing).not.toContain("MSPM0 SDK");
  });

  it("缺 CCS 时不再重复要求严格验证——没有 CCS 根本没法验证", () => {
    const missing = missingRequirements(
      readyCcsState({ environment: ccsEnvironment({ ccsExecutable: null }), validatedPath: "" }),
    );
    expect(missing).toContain("CCS（严格验证必需）");
    expect(missing).not.toContain("CCS 严格构建验证");
  });

  it("工程路径为空时不会把「空 === 空」误判成已验证", () => {
    const missing = missingRequirements(readyCcsState({ projectPath: "", validatedPath: "" }));
    expect(missing).toContain("CCS 严格构建验证");
  });
});

describe("isValidated", () => {
  it("工程路径为空时不能把「空 === 空」判成已验证", () => {
    expect(isValidated(readyCcsState({ projectPath: "", validatedPath: "" }))).toBe(false);
  });

  it("验证过的必须是当前这个工程", () => {
    expect(isValidated(readyCcsState())).toBe(true);
    expect(isValidated(readyCcsState({ validatedPath: "D:\\projects\\另一个" }))).toBe(false);
  });
});

describe("conversionCaption", () => {
  it("有缺项时列出缺什么", () => {
    expect(conversionCaption(readyCcsState({ outputPath: "" }))).toBe("还需设置：输出目录");
  });

  it("验证通过后明确说可以转换", () => {
    expect(conversionCaption(readyCcsState())).toBe("源工程验证通过，可以开始转换");
  });

  it("Keil 方向未验证时是建议而不是阻止", () => {
    const caption = conversionCaption(
      readyCcsState({
        inspection: { kind: "keil" },
        environment: ccsEnvironment({ projectKind: "keil" }),
        validatedPath: "",
      }),
    );
    expect(caption).toBe("可以转换，建议先执行构建验证");
  });
});

describe("sourceToolAvailable", () => {
  it("按源工程的方向看对应工具链在不在", () => {
    expect(sourceToolAvailable({ kind: "ccs" }, ccsEnvironment())).toBe(true);
    expect(sourceToolAvailable({ kind: "ccs" }, ccsEnvironment({ ccsExecutable: null }))).toBe(false);
    expect(sourceToolAvailable({ kind: "keil" }, ccsEnvironment({ keilExecutable: null }))).toBe(false);
    // CCS 缺失不影响 Keil 源工程的验证。
    expect(sourceToolAvailable({ kind: "keil" }, ccsEnvironment({ ccsExecutable: null }))).toBe(true);
  });

  it("缺少工程或环境时一律不可用", () => {
    expect(sourceToolAvailable(null, ccsEnvironment())).toBe(false);
    expect(sourceToolAvailable({ kind: "ccs" }, null)).toBe(false);
  });
});

describe("keilSetupReady", () => {
  it("一键配置要 SDK、Keil 和 SysConfig 三者齐备", () => {
    const facts = { sdkPath: "a", keilPath: "b", sysconfigPath: "c" };
    expect(keilSetupReady(facts)).toBe(true);
    expect(keilSetupReady({ ...facts, sysconfigPath: null })).toBe(false);
    expect(keilSetupReady(null)).toBe(false);
  });
});

describe("isCancellation", () => {
  it("只认那条与 converter-core 约定的消息", () => {
    expect(isCancellation(BUILD_CANCELLED)).toBe(true);
    expect(isCancellation(new Error(BUILD_CANCELLED))).toBe(true);
    expect(isCancellation("CCS 调用失败")).toBe(false);
    // 加了前缀就不该再算取消——后端保证不加，这里守住前端这一侧的判据。
    expect(isCancellation(`CCS 调用失败：${BUILD_CANCELLED}`)).toBe(false);
  });
});

describe("errorMessage", () => {
  it("字符串、Error 和其它值都要能变成可读文本", () => {
    expect(errorMessage("炸了")).toBe("炸了");
    expect(errorMessage(new Error("炸了"))).toBe("炸了");
    expect(errorMessage({ code: 5 })).toBe('{"code":5}');
  });
});

describe("kindLabel", () => {
  it("给界面用的显示名", () => {
    expect(kindLabel("ccs")).toBe("CCS");
    expect(kindLabel("keil")).toBe("Keil");
  });
});
