/**
 * 前端的准入规则与几个共用判据，全部是纯函数。
 *
 * 抽出来是为了能测：`main.ts` 在 import 时就会执行 `app.innerHTML = ...`，
 * 在 Node 里 import 必然抛错，所以只要规则还写在那个文件里，就一行都测不到。
 * 而这里面恰恰有 docs/architecture.md 明文规定为「业务规则不是 UI 建议」的
 * 「CCS → Keil 必须先过严格构建验证」。
 *
 * 状态一律通过参数显式传入，不读模块级可变量——那也是 main.ts 里没法测的原因之一。
 */

export type ProjectKind = "ccs" | "keil";

/** 与 converter-core 的 `BUILD_CANCELLED` 必须逐字相同。 */
export const BUILD_CANCELLED = "构建已被用户取消";

/** 判断准入时用得到的那部分环境信息。字段与 `EnvironmentDiscovery` 同名。 */
export interface EnvironmentFacts {
  projectKind: ProjectKind;
  sdkPath: string | null;
  packPath: string | null;
  ccsExecutable: string | null;
  keilExecutable: string | null;
}

export interface KeilSetupFacts {
  sdkPath: string | null;
  keilPath: string | null;
  sysconfigPath: string | null;
}

/** 计算「还能不能转换」时需要知道的全部事实。 */
export interface ConversionState {
  /** 工程解析结果；null 表示还没解析。 */
  inspection: { kind: ProjectKind } | null;
  environment: EnvironmentFacts | null;
  /** 当前填在输入框里的工程路径。 */
  projectPath: string;
  /** 已经通过构建验证的那个工程路径；与 projectPath 不等就说明验证已失效。 */
  validatedPath: string;
  /** 上一次构建验证是否以失败告终。 */
  validationFailed: boolean;
  outputPath: string;
}

export function kindLabel(kind: ProjectKind): string {
  return kind === "ccs" ? "CCS" : "Keil";
}

export function errorMessage(error: unknown): string {
  return typeof error === "string" ? error : error instanceof Error ? error.message : JSON.stringify(error);
}

export function isCancellation(error: unknown): boolean {
  return errorMessage(error) === BUILD_CANCELLED;
}

/**
 * 环境是否齐备到可以转换。
 *
 * CCS → Keil 额外要求 Pack 和 CCS：前者是生成 Keil 工程必需的器件支持包，
 * 后者是严格构建验证的前提。Keil → CCS 只要有 SDK 就行。
 */
export function environmentReady(found: EnvironmentFacts | null): boolean {
  return Boolean(
    found?.sdkPath && (found.projectKind !== "ccs" || (found.packPath && found.ccsExecutable)),
  );
}

export function keilSetupReady(found: KeilSetupFacts | null): boolean {
  return Boolean(found?.sdkPath && found.keilPath && found.sysconfigPath);
}

/** 源工程所在方向的工具链在不在——决定「构建验证」按钮能不能点。 */
export function sourceToolAvailable(
  inspection: { kind: ProjectKind } | null,
  environment: EnvironmentFacts | null,
): boolean {
  if (!inspection || !environment) return false;
  return inspection.kind === "ccs"
    ? Boolean(environment.ccsExecutable)
    : Boolean(environment.keilExecutable);
}

/**
 * 还缺哪些东西才能转换。返回空数组即可以转换。
 *
 * 顺序就是界面上提示给用户的顺序，从「最基础的还没做」排到「最后一步」。
 */
/**
 * 源工程是否已经通过构建验证。
 *
 * 「路径非空」这个前提不能省：`projectPath` 和 `validatedPath` 初始都是空串，
 * 直接比相等会把「什么都还没做」判成「已验证」。
 */
export function isValidated(state: ConversionState): boolean {
  return Boolean(state.projectPath) && state.validatedPath === state.projectPath;
}

export function missingRequirements(state: ConversionState): string[] {
  const { inspection, environment, outputPath } = state;
  const isCcs = inspection?.kind === "ccs";
  const validated = isValidated(state);
  const validationFailed = state.validationFailed;
  return [
    !inspection && "源工程",
    inspection && !environment?.sdkPath && "MSPM0 SDK",
    isCcs && !environment?.packPath && "CMSIS Pack",
    isCcs && !environment?.ccsExecutable && "CCS（严格验证必需）",
    // CCS → Keil 的严格验证是硬性前置：普通编译不会报告未使用 section 里的 Error，
    // 而那些符号转到 Keil 之后仍会参与链接。后端 convert_project 也会独立复核这条。
    isCcs && environment?.ccsExecutable && !validated && !validationFailed && "CCS 严格构建验证",
    validationFailed && (isCcs ? "修复严格构建 Error" : "修复构建错误"),
    !outputPath && "输出目录",
  ].filter((value): value is string => typeof value === "string");
}

/** 转换按钮下方那行说明文字。 */
export function conversionCaption(state: ConversionState): string {
  const missing = missingRequirements(state);
  if (missing.length) return `还需设置：${missing.join("、")}`;
  return isValidated(state)
    ? "源工程验证通过，可以开始转换"
    : "可以转换，建议先执行构建验证";
}
