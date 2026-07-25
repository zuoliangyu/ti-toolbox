import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { relaunch } from "@tauri-apps/plugin-process";
import { check } from "@tauri-apps/plugin-updater";
import "./styles.css";

type ProjectKind = "ccs" | "keil";
type AppMode = "convert" | "setup" | "settings";
type ColorTheme = "ti-red" | "tech-blue" | "teal" | "violet";

interface EnvironmentDiscovery {
  projectKind: ProjectKind;
  device: string;
  sdkPath: string | null;
  sdkVersion: string | null;
  packPath: string | null;
  packName: string | null;
  packVersion: string | null;
  packInstalled: boolean;
  packDownloadUrl: string | null;
  ccsPath: string | null;
  ccsExecutable: string | null;
  keilPath: string | null;
  keilExecutable: string | null;
  sysconfigPath: string | null;
  sysconfigExecutable: string | null;
  warnings: string[];
}

interface KeilEnvironmentDiscovery {
  sdkPath: string | null;
  sdkVersion: string | null;
  keilPath: string | null;
  keilExecutable: string | null;
  sysconfigPath: string | null;
  sysconfigExecutable: string | null;
  warnings: string[];
}

interface KeilSysConfigResult {
  changed: boolean;
  slot: number;
  title: string;
  updatedFiles: string[];
  backupFiles: string[];
}

interface ProjectFile {
  path: string;
  group: string;
  fileType: string;
}

interface ProjectInspection {
  kind: ProjectKind;
  targetKind: ProjectKind;
  name: string;
  device: string;
  files: ProjectFile[];
  includePaths: string[];
  defines: string[];
  warnings: string[];
}

interface ConversionReport {
  sourceKind: ProjectKind;
  targetKind: ProjectKind;
  device: string;
  outputPath: string;
  generatedFiles: string[];
  warnings: string[];
}

interface BuildValidationReport {
  success: boolean;
  summary: string;
  log: string;
  logPath: string | null;
  validatedProjectPath: string | null;
  cleanupPath: string | null;
}

const app = document.querySelector<HTMLElement>("#app");
if (!app) throw new Error("缺少 #app");

const appIcon = new URL("../src-tauri/icons/icon.ico", import.meta.url).href;

app.innerHTML = `
  <div class="app-shell">
    <aside class="app-sidebar">
      <div class="brand">
        <img src="${appIcon}" alt="" />
        <div><strong>TI工具箱</strong><span>v0.2.0</span></div>
      </div>

      <nav class="mode-tabs" aria-label="功能切换">
        <button id="mode-convert" data-mode="convert" aria-pressed="true">
          <b aria-hidden="true">↔</b><span><strong>工程转换</strong><small>CCS ↔ Keil</small></span>
        </button>
        <button id="mode-setup" data-mode="setup" aria-pressed="false">
          <b aria-hidden="true">⌁</b><span><strong>环境配置</strong><small>无需选择工程</small></span>
        </button>
        <button id="mode-settings" data-mode="settings" aria-pressed="false">
          <b aria-hidden="true">◉</b><span><strong>界面设置</strong><small>MD3 配色预设</small></span>
        </button>
      </nav>

      <div class="sidebar-actions">
        <button id="check-update"><span aria-hidden="true">↑</span>检查更新</button>
        <button id="show-about"><span aria-hidden="true">i</span>关于作者与项目</button>
      </div>
      <div class="local-note"><span></span><strong>所有操作均在本机完成</strong></div>
    </aside>

    <section class="app-workspace">

    <dialog class="about-dialog" id="about-dialog" aria-labelledby="about-title">
      <div class="about-heading">
        <img src="${appIcon}" alt="" />
        <div><h2 id="about-title">关于 TI工具箱</h2><p>作者：zuoliangyu</p></div>
      </div>
      <div class="about-links">
        <button type="button" id="author-bilibili"><strong>哔哩哔哩主页</strong><span>space.bilibili.com/27619688</span></button>
        <button type="button" id="project-github"><strong>GitHub 仓库</strong><span>github.com/zuoliangyu/ti-toolbox</span></button>
      </div>
      <form method="dialog"><button value="close">关闭</button></form>
    </dialog>

    <header class="workspace-header">
      <div>
        <h1 id="hero-title">工程转换</h1>
      </div>
      <div class="direction-box">
        <small id="hero-side-label">当前方向</small>
        <strong id="direction">等待识别工程</strong>
      </div>
    </header>

    <main class="workspace-content">
      <nav class="progress conversion-only" aria-label="转换步骤">
        <div id="project-progress" data-state="idle"><b>1</b><span><strong>源工程</strong></span></div>
        <i></i>
        <div id="resource-progress" data-state="idle"><b>2</b><span><strong>开发环境</strong></span></div>
        <i></i>
        <div id="output-progress" data-state="idle"><b>3</b><span><strong>输出目录</strong></span></div>
      </nav>

      <div class="workflow-grid">
        <div class="conversion-core conversion-only">
          <section class="workflow-section" id="project-step" data-state="idle">
            <header class="section-title">
              <div><h2>选择源工程</h2></div>
              <div class="section-actions">
                <button class="text-button" id="validate-source" disabled>构建验证</button>
                <button class="text-button" id="inspect-project">解析工程</button>
              </div>
            </header>
            <label>
              <span>工程目录</span>
              <div class="path-control"><input id="project-path" readonly placeholder="CCS 目录含 .cproject；Keil 目录含 .uvprojx" /><button id="pick-project">选择工程</button></div>
            </label>
            <div class="build-mode">
              <label>
                <span>CCS 验证方式</span>
                <select id="ccs-build-mode">
                  <option value="temporary">临时目录验证（推荐，不修改原工程）</option>
                  <option value="in-place">原工程直接构建（更新 Debug/SysConfig）</option>
                </select>
              </label>
              <p><strong class="build-recommendation">CCS → Keil 必须通过严格验证</strong>；Keil → CCS 可按需验证。</p>
            </div>
            <div class="inspection empty" id="inspection">请先选择工程，工具会自动识别转换方向。</div>
          </section>

          <section class="workflow-section" id="output-step" data-state="idle">
            <header class="section-title">
              <div><h2>设置输出目录</h2><p>只允许使用空目录</p></div>
            </header>
            <label>
              <span>目标工程目录</span>
              <div class="path-control"><input id="output-path" readonly placeholder="请选择不存在或完全空白的目录" /><button id="pick-output">选择目录</button></div>
            </label>
          </section>
        </div>

        <section class="workflow-section" id="resource-step" data-state="idle">
          <header class="section-title">
              <div><h2 id="resource-title">开发环境</h2></div>
              <div class="section-actions">
              <button class="text-button" id="detect-environment" disabled>自动检测</button>
            </div>
          </header>
          <div class="field-grid">
            <label>
              <span>MSPM0 SDK 根目录（必需）</span>
              <div class="path-control"><input id="sdk-path" readonly placeholder="包含 .metadata/product.json 的目录" /><button id="pick-sdk">浏览</button></div>
            </label>
            <label>
              <span id="pack-label">CMSIS Pack（CCS → Keil 必需）</span>
              <div class="path-control"><input id="pack-path" readonly placeholder="自动检测已安装 Pack，或选择 .pack/.pdsc" /><button id="pick-pack">浏览</button></div>
              <small class="field-hint">可选择 TexasInstruments Pack 目录、.pack 或 .pdsc 文件。</small>
            </label>
            <label class="conversion-only-field">
              <span>CCS 安装目录（CCS → Keil 必需）</span>
              <div class="path-control"><input id="ccs-path" readonly placeholder="例如 D:\\ti\\ccs2100\\ccs\\theia" /><button id="pick-ccs">浏览</button></div>
            </label>
            <label>
              <span id="keil-label">Keil 安装目录（可选）</span>
              <div class="path-control"><input id="keil-path" readonly placeholder="例如 D:\\Keil_v5" /><button id="pick-keil">浏览</button></div>
            </label>
            <label>
              <span id="sysconfig-label">SysConfig 根目录（可选）</span>
              <div class="path-control"><input id="sysconfig-path" readonly placeholder="需包含 sysconfig_gui.bat 与 sysconfig_cli.bat" /><button id="pick-sysconfig">浏览</button></div>
            </label>
            <label class="search-depth-field">
              <span>工具目录向下搜索层级</span>
              <select id="tool-search-depth">
                <option value="0">0 级（仅当前目录）</option>
                <option value="1">1 级</option>
                <option value="2">2 级（默认）</option>
                <option value="3">3 级</option>
                <option value="4">4 级（最大）</option>
              </select>
            </label>
          </div>
          <div class="inline-result muted resource-result" id="resource-result">
            <span></span><p>解析工程后可自动检测环境。</p>
            <button class="text-button" id="pack-download" hidden>打开 Pack 下载页</button>
          </div>
        </section>
      </div>

      <section class="conversion-panel conversion-only">
        <div class="conversion-info">
          <div class="status muted" id="status" role="status" aria-live="polite">
            <strong>尚未选择工程</strong><span>完成三项配置后即可转换。</span>
          </div>
          <div class="safety-note"><span>✓ CCS → Keil 严格验证前置</span><span>✓ 不覆盖目标文件</span></div>
        </div>
        <button class="primary" id="convert" disabled><strong>开始转换</strong><small id="convert-caption">请先完成资源、工程和输出配置</small></button>
      </section>

      <section class="setup-panel setup-only">
        <div>
          <div class="status muted" id="setup-status" role="status" aria-live="polite">
            <strong>等待检测 Keil TI 环境</strong><span>自动查找 SDK、Keil 与 SysConfig 后即可一键配置。</span>
          </div>
          <div class="safety-note"><span>✓ 自动备份</span><span>✓ 不覆盖其他 Keil Tools</span></div>
        </div>
        <button class="primary" id="configure-sysconfig" disabled><strong>一键配置 Keil TI 环境</strong><small>更新 SDK 配置并写入 Keil Tools 菜单</small></button>
      </section>

      <section class="settings-panel settings-only" aria-labelledby="theme-settings-title">
        <header class="settings-heading">
          <div><h2 id="theme-settings-title">全局配色</h2><p>选择后立即生效并自动保存。</p></div>
        </header>
        <div class="theme-options" role="radiogroup" aria-label="MD3 配色预设">
          <button type="button" data-color-theme="ti-red" role="radio" aria-checked="false">
            <span class="theme-preview theme-red"><i></i><i></i><i></i></span>
            <strong>TI 红</strong>
          </button>
          <button type="button" data-color-theme="tech-blue" role="radio" aria-checked="false">
            <span class="theme-preview theme-blue"><i></i><i></i><i></i></span>
            <strong>科技蓝</strong>
          </button>
          <button type="button" data-color-theme="teal" role="radio" aria-checked="false">
            <span class="theme-preview theme-teal"><i></i><i></i><i></i></span>
            <strong>青绿色</strong>
          </button>
          <button type="button" data-color-theme="violet" role="radio" aria-checked="false">
            <span class="theme-preview theme-violet"><i></i><i></i><i></i></span>
            <strong>紫色</strong>
          </button>
        </div>
        <div class="settings-status muted" id="settings-status" role="status" aria-live="polite">
          <strong>当前配色：TI 红</strong><span>设置已保存在本机。</span>
        </div>
      </section>
    </main>

    </section>
  </div>
`;

const sdkInput = element<HTMLInputElement>("sdk-path");
const packInput = element<HTMLInputElement>("pack-path");
const ccsInput = element<HTMLInputElement>("ccs-path");
const keilInput = element<HTMLInputElement>("keil-path");
const sysconfigInput = element<HTMLInputElement>("sysconfig-path");
const projectInput = element<HTMLInputElement>("project-path");
const outputInput = element<HTMLInputElement>("output-path");
const resourceResult = element<HTMLElement>("resource-result");
const inspectionView = element<HTMLElement>("inspection");
const statusView = element<HTMLElement>("status");
const directionView = element<HTMLElement>("direction");
const convertButton = element<HTMLButtonElement>("convert");
const convertCaption = element<HTMLElement>("convert-caption");
const validateSourceButton = element<HTMLButtonElement>("validate-source");
const ccsBuildMode = element<HTMLSelectElement>("ccs-build-mode");
const toolSearchDepth = element<HTMLSelectElement>("tool-search-depth");
const detectEnvironmentButton = element<HTMLButtonElement>("detect-environment");
const configureSysconfigButton = element<HTMLButtonElement>("configure-sysconfig");
const packDownloadButton = element<HTMLButtonElement>("pack-download");
const setupStatusView = element<HTMLElement>("setup-status");
const modeConvertButton = element<HTMLButtonElement>("mode-convert");
const modeSetupButton = element<HTMLButtonElement>("mode-setup");
const modeSettingsButton = element<HTMLButtonElement>("mode-settings");
const settingsStatusView = element<HTMLElement>("settings-status");
const colorThemeButtons = [...document.querySelectorAll<HTMLButtonElement>("[data-color-theme]")];
const heroTitle = element<HTMLElement>("hero-title");
const heroSideLabel = element<HTMLElement>("hero-side-label");
const resourceTitle = element<HTMLElement>("resource-title");
const packLabel = element<HTMLElement>("pack-label");
const keilLabel = element<HTMLElement>("keil-label");
const sysconfigLabel = element<HTMLElement>("sysconfig-label");
const aboutDialog = element<HTMLDialogElement>("about-dialog");

let environment: EnvironmentDiscovery | null = null;
let setupEnvironment: KeilEnvironmentDiscovery | null = null;
let inspection: ProjectInspection | null = null;
const savedMode = setting("mode", "convert");
let appMode: AppMode = savedMode === "setup" || savedMode === "settings" ? savedMode : "convert";
const savedColorTheme = setting("colorTheme", "ti-red");
let colorTheme: ColorTheme = isColorTheme(savedColorTheme) ? savedColorTheme : "ti-red";
let sourceValidatedPath = "";
let sourceValidationFailed = false;
let conversionProjectPath = "";
let sourceCleanupPath: string | null = null;
let activeBuildOperation = "";
let liveLogView: HTMLPreElement | null = null;

sdkInput.value = setting("sdkPath");
packInput.value = setting("packPath");
ccsInput.value = setting("ccsPath");
keilInput.value = setting("keilPath");
sysconfigInput.value = setting("sysconfigPath");
toolSearchDepth.value = setting("toolSearchDepth", "2");
applyColorTheme(colorTheme);

void listen<[string, string]>("build-log", ({ payload: [operationId, chunk] }) => {
  if (operationId !== activeBuildOperation || !liveLogView) return;
  liveLogView.textContent += chunk;
  liveLogView.scrollTop = liveLogView.scrollHeight;
});

modeConvertButton.addEventListener("click", () => setMode("convert"));
modeSetupButton.addEventListener("click", () => setMode("setup"));
modeSettingsButton.addEventListener("click", () => setMode("settings"));
colorThemeButtons.forEach((button) => button.addEventListener("click", () => {
  const theme = button.dataset.colorTheme;
  if (isColorTheme(theme)) applyColorTheme(theme);
}));
element("check-update").addEventListener("click", () => void checkForUpdates(true));
element("show-about").addEventListener("click", () => aboutDialog.showModal());
element("author-bilibili").addEventListener("click", () => void openExternalLink("https://space.bilibili.com/27619688"));
element("project-github").addEventListener("click", () => void openExternalLink("https://github.com/zuoliangyu/ti-toolbox"));

element("pick-sdk").addEventListener("click", async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: sdkInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    sdkInput.value = selected;
    saveSetting("sdkPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
});

element("pick-pack").addEventListener("click", async () => {
  const selected = await open({
    multiple: false,
    defaultPath: packInput.value || undefined,
    filters: [{ name: "CMSIS Pack", extensions: ["pack", "pdsc"] }],
  });
  if (typeof selected === "string") {
    await discardSourceValidation();
    packInput.value = selected;
    saveSetting("packPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
});

element("pick-ccs").addEventListener("click", async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: ccsInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    ccsInput.value = selected;
    saveSetting("ccsPath", selected);
    environment = null;
    if (inspection) await detectEnvironment();
  }
});

element("pick-keil").addEventListener("click", async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: keilInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    keilInput.value = selected;
    saveSetting("keilPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
});

element("pick-sysconfig").addEventListener("click", async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: sysconfigInput.value || undefined });
  if (typeof selected === "string") {
    sysconfigInput.value = selected;
    saveSetting("sysconfigPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
});

toolSearchDepth.addEventListener("change", async () => {
  await discardSourceValidation();
  saveSetting("toolSearchDepth", toolSearchDepth.value);
  environment = null;
  setupEnvironment = null;
  if (inspection || appMode === "setup") await detectEnvironment();
});

element("pick-project").addEventListener("click", async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: projectInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    projectInput.value = selected;
    inspection = null;
    environment = null;
    packDownloadButton.hidden = true;
    markStep("resource", "idle");
    await inspectProject();
  }
});

element("pick-output").addEventListener("click", async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: outputInput.value || undefined });
  if (typeof selected === "string") {
    outputInput.value = selected;
    markStep("output", "ready");
    showStatus("输出目录已设置", "目标工程将写入所选空目录。");
    updateActionState();
  }
});

element("inspect-project").addEventListener("click", inspectProject);
detectEnvironmentButton.addEventListener("click", detectEnvironment);
configureSysconfigButton.addEventListener("click", configureKeilSysconfig);
packDownloadButton.addEventListener("click", openPackDownload);
validateSourceButton.addEventListener("click", validateSourceProject);
ccsBuildMode.addEventListener("change", () => void discardSourceValidation());
convertButton.addEventListener("click", convertProject);
void setMode(appMode).then(() => checkForUpdates());

async function checkForUpdates(manual = false): Promise<void> {
  let installing = false;
  try {
    if (manual) setBusy(true, "正在检查更新", "正在连接 GitHub Releases…");
    const update = await check();
    if (!update) {
      if (manual) {
        showCurrentStatus("当前已是最新版本", "没有发现可用更新。");
      }
      return;
    }
    const notes = (update.body?.trim() || "本版本未提供更新说明。").replace(/^###\s+/gm, "");
    if (!window.confirm(`发现新版本 ${update.version}\n\n更新内容：\n${notes}\n\n是否立即下载并安装？`)) return;
    installing = true;
    setBusy(true, `正在更新到 ${update.version}`, "下载完成后应用将自动重启…");
    await update.downloadAndInstall();
    await relaunch();
  } catch (error) {
    if (installing || manual) {
      showCurrentStatus(installing ? "自动更新失败" : "检查更新失败", errorMessage(error), true);
    } else {
      console.warn("检查更新失败", error);
    }
  } finally {
    if (installing || manual) setBusy(false);
  }
}

async function openExternalLink(url: string): Promise<void> {
  try {
    await invoke("open_external_link", { url });
  } catch (error) {
    window.alert(errorMessage(error));
  }
}

async function setMode(mode: AppMode): Promise<void> {
  appMode = mode;
  saveSetting("mode", mode);
  document.body.dataset.mode = mode;
  modeConvertButton.setAttribute("aria-pressed", String(mode === "convert"));
  modeSetupButton.setAttribute("aria-pressed", String(mode === "setup"));
  modeSettingsButton.setAttribute("aria-pressed", String(mode === "settings"));
  if (mode === "settings") {
    heroTitle.textContent = "界面设置";
    heroSideLabel.textContent = "当前配色";
    directionView.textContent = colorThemeLabel(colorTheme);
    directionView.classList.add("ready");
    showSettingsStatus(`当前配色：${colorThemeLabel(colorTheme)}`, "设置已保存在本机。");
  } else if (mode === "setup") {
    heroTitle.textContent = "Keil TI 环境配置";
    heroSideLabel.textContent = "当前功能";
    directionView.textContent = "Keil TI 环境配置";
    directionView.classList.add("ready");
    resourceTitle.textContent = "环境路径";
    packLabel.textContent = "CMSIS Pack（手动安装，可选）";
    keilLabel.textContent = "Keil 安装目录（必需）";
    sysconfigLabel.textContent = "SysConfig 根目录（必需）";
    packDownloadButton.hidden = false;
    if (setupEnvironment) renderKeilEnvironment(setupEnvironment);
    else await detectKeilEnvironment();
  } else {
    heroTitle.textContent = "工程转换";
    heroSideLabel.textContent = "当前方向";
    directionView.textContent = inspection
      ? `${kindLabel(inspection.kind)} → ${kindLabel(inspection.targetKind)}`
      : "等待识别工程";
    directionView.classList.toggle("ready", Boolean(inspection));
    resourceTitle.textContent = "开发环境";
    packLabel.textContent = "CMSIS Pack（CCS → Keil 必需）";
    keilLabel.textContent = "Keil 安装目录（可选）";
    sysconfigLabel.textContent = "SysConfig 根目录（可选）";
    if (environment) renderEnvironment(environment);
    else {
      resourceResult.className = "inline-result muted resource-result";
      resourceResult.replaceChildren(
        resultDot(),
        textBlock("p", "解析工程后可自动检测 SDK、Pack、CCS、Keil 与 SysConfig。"),
        packDownloadButton,
      );
      packDownloadButton.hidden = true;
    }
  }
  updateActionState();
}

async function detectEnvironment(): Promise<void> {
  if (appMode === "setup") {
    await detectKeilEnvironment();
    return;
  }
  if (!inspection || !projectInput.value) return;
  setBusy(true, "正在自动检测开发环境", "按当前转换方向查找 SDK、Pack、CCS、Keil 与 SysConfig…");
  try {
    environment = await invoke<EnvironmentDiscovery>("discover_environment", {
      request: {
        projectPath: projectInput.value,
        sdkPath: sdkInput.value,
        packPath: packInput.value,
        ccsPath: ccsInput.value,
        keilPath: keilInput.value,
        sysconfigPath: sysconfigInput.value,
        searchDepth: Number(toolSearchDepth.value),
      },
    });
    applyDiscoveredPath(sdkInput, "sdkPath", environment.sdkPath);
    applyDiscoveredPath(packInput, "packPath", environment.packPath);
    applyDiscoveredPath(ccsInput, "ccsPath", environment.ccsPath);
    applyDiscoveredPath(keilInput, "keilPath", environment.keilPath);
    applyDiscoveredPath(sysconfigInput, "sysconfigPath", environment.sysconfigPath);
    renderEnvironment(environment);
    const ready = environmentReady();
    markStep("resource", ready ? "ready" : "error");
    showStatus(
      ready ? "开发环境已就绪" : "开发环境仍缺少必需资源",
      ready
        ? inspection.kind === "ccs"
          ? "请先执行 CCS 严格构建验证，通过后才能转换。"
          : "可以设置输出目录并按需执行源工程构建验证。"
        : "请根据红色提示补充必需的 SDK、Pack 或 CCS。",
      !ready,
    );
  } catch (error) {
    environment = null;
    packDownloadButton.hidden = true;
    resourceResult.className = "inline-result error resource-result";
    resourceResult.replaceChildren(resultDot(), textBlock("p", errorMessage(error)), packDownloadButton);
    markStep("resource", "error");
    showStatus("环境检测失败", errorMessage(error), true);
  } finally {
    setBusy(false);
  }
}

async function detectKeilEnvironment(): Promise<void> {
  environment = null;
  setBusy(true, "正在检测 Keil TI 环境", "查找 MSPM0 SDK、Keil 与 SysConfig…");
  try {
    setupEnvironment = await invoke<KeilEnvironmentDiscovery>("discover_keil_environment", {
      request: {
        sdkPath: sdkInput.value,
        keilPath: keilInput.value,
        sysconfigPath: sysconfigInput.value,
        searchDepth: Number(toolSearchDepth.value),
      },
    });
    applyDiscoveredPath(sdkInput, "sdkPath", setupEnvironment.sdkPath);
    applyDiscoveredPath(keilInput, "keilPath", setupEnvironment.keilPath);
    applyDiscoveredPath(sysconfigInput, "sysconfigPath", setupEnvironment.sysconfigPath);
    renderKeilEnvironment(setupEnvironment);
  } catch (error) {
    setupEnvironment = null;
    resourceResult.className = "inline-result error resource-result";
    resourceResult.replaceChildren(resultDot(), textBlock("p", errorMessage(error)), packDownloadButton);
    packDownloadButton.hidden = false;
    showSetupStatus("环境检测失败", errorMessage(error), true);
  } finally {
    setBusy(false);
  }
}

function renderEnvironment(found: EnvironmentDiscovery): void {
  const pack = inspection?.kind === "ccs"
    ? found.packName
      ? `${found.packName} ${found.packVersion ?? ""} · ${found.packInstalled ? "Keil 已安装" : "未安装，请下载后安装"}`
      : "未找到支持当前芯片的 Pack"
    : "当前方向不需要 Pack";
  const lines = [
    `SDK：${found.sdkVersion ? `${found.sdkVersion} · ${found.sdkPath}` : "未找到（必需）"}`,
    `Pack：${pack}`,
    `CCS：${found.ccsExecutable ?? (inspection?.kind === "ccs" ? "未找到（严格构建验证必需）" : "未找到（仅影响 CCS 目标构建验证）")}`,
    `Keil：${found.keilExecutable ?? "未找到（仅影响 Keil 构建验证）"}`,
    `SysConfig：${found.sysconfigExecutable ?? "未找到（已有生成文件仍可转换）"}`,
    ...found.warnings.map((warning) => `提示：${warning}`),
  ];
  const ready = environmentReady(found);
  resourceResult.className = `inline-result ${ready ? "success" : "error"} resource-result`;
  packDownloadButton.hidden = found.packInstalled || !found.packDownloadUrl;
  resourceResult.replaceChildren(resultDot(), textBlock("p", lines.join("\n")), packDownloadButton);
}

function renderKeilEnvironment(found: KeilEnvironmentDiscovery): void {
  const ready = keilSetupReady(found);
  const lines = [
    `SDK：${found.sdkVersion ? `${found.sdkVersion} · ${found.sdkPath}` : "未找到（必需）"}`,
    `Keil：${found.keilExecutable ?? "未找到（必需）"}`,
    `SysConfig：${found.sysconfigExecutable ?? "未找到（必需）"}`,
    `Pack：${packInput.value || "请手动安装到 Keil ARM\\PACK 或 ARM\\Packs；不影响 SysConfig 配置"}`,
    ...found.warnings.map((warning) => `提示：${warning}`),
  ];
  resourceResult.className = `inline-result ${ready ? "success" : "error"} resource-result`;
  resourceResult.replaceChildren(resultDot(), textBlock("p", lines.join("\n")), packDownloadButton);
  packDownloadButton.hidden = false;
  markStep("resource", ready ? "ready" : "error");
  showSetupStatus(
    ready ? "Keil TI 环境已就绪" : "仍缺少一键配置所需路径",
    ready ? "可以执行一键配置；操作前会再次确认。" : "请根据红色提示补充 SDK、Keil 或 SysConfig。",
    !ready,
  );
}

async function configureKeilSysconfig(): Promise<void> {
  if (!setupEnvironment?.sdkPath || !setupEnvironment.keilPath || !setupEnvironment.sysconfigPath) return;
  const message = `将备份并更新以下 SDK 配置：\n${setupEnvironment.sdkPath}\\tools\\keil\\syscfg.bat\n${setupEnvironment.sdkPath}\\tools\\keil\\MSPM0_SDK_syscfg_menu_import.cfg\n\n同时写入当前用户的 Keil Tools 菜单。是否继续？`;
  if (!window.confirm(message)) return;
  setBusy(true, "正在配置 Keil SysConfig", "备份 SDK 配置并更新 Keil Tools 菜单…");
  try {
    const result = await invoke<KeilSysConfigResult>("configure_keil_sysconfig", {
      request: {
        sdkPath: setupEnvironment.sdkPath,
        keilPath: setupEnvironment.keilPath,
        sysconfigPath: setupEnvironment.sysconfigPath,
        searchDepth: Number(toolSearchDepth.value),
      },
    });
    showSetupStatus(
      result.changed ? "Keil SysConfig 配置完成" : "Keil SysConfig 已经配置完成",
      `Tools 槽位 ${result.slot} · ${result.title}${result.updatedFiles.length ? ` · 已更新 ${result.updatedFiles.length} 个 SDK 文件` : ""}${result.backupFiles.length ? ` · 已创建 ${result.backupFiles.length} 个备份` : ""}`,
    );
  } catch (error) {
    showSetupStatus("Keil SysConfig 配置失败", errorMessage(error), true);
  } finally {
    setBusy(false);
  }
}

async function openPackDownload(): Promise<void> {
  const url = appMode === "setup"
    ? "https://www.keil.arm.com/packs/?q=MSPM0"
    : environment?.packDownloadUrl;
  if (!url) return;
  try {
    await invoke("open_external_link", { url });
  } catch (error) {
    showStatus("无法打开 Pack 下载页", errorMessage(error), true);
  }
}

function applyDiscoveredPath(input: HTMLInputElement, storageKey: string, value: string | null): void {
  if (!value) return;
  input.value = value;
  saveSetting(storageKey, value);
}

async function inspectProject(): Promise<void> {
  if (!projectInput.value) {
    showStatus("尚未选择工程", "请选择 CCS 或 Keil 工程目录。", true);
    return;
  }
  await discardSourceValidation();
  environment = null;
  markStep("resource", "idle");
  setBusy(true, "正在解析源工程", "读取工程配置和文件清单…");
  let parsed = false;
  try {
    inspection = await invoke<ProjectInspection>("inspect_project", { projectPath: projectInput.value });
    renderInspection(inspection);
    directionView.textContent = `${kindLabel(inspection.kind)} → ${kindLabel(inspection.targetKind)}`;
    directionView.classList.add("ready");
    markStep("project", "ready");
    showStatus(`已解析 ${inspection.name}`, `${inspection.device} · ${inspection.files.length} 个工程文件；正在检测所需环境`);
    parsed = true;
  } catch (error) {
    inspection = null;
    inspectionView.className = "inspection error";
    inspectionView.textContent = errorMessage(error);
    directionView.textContent = "工程解析失败";
    directionView.classList.remove("ready");
    markStep("project", "error");
    showStatus("工程解析失败", errorMessage(error), true);
  } finally {
    setBusy(false);
  }
  if (parsed) await detectEnvironment();
}

async function validateSourceProject(): Promise<void> {
  if (!inspection || !sourceToolAvailable()) return;
  const ccsInPlace = ccsBuildMode.value === "in-place";
  if (inspection.kind === "ccs" && ccsInPlace && !window.confirm("原工程直接构建会执行 CCS Clean + Full Build，并更新源工程的 Debug、SysConfig 等构建产物。是否继续？")) return;
  setBusy(true, `正在执行 ${kindLabel(inspection.kind)} 构建验证`, inspection.kind === "ccs" ? `${ccsInPlace ? "在原工程" : "在临时副本"}执行 Clean + Full Build，再关闭未使用 section 消除进行严格链接…` : "调用 Keil 构建源工程…");
  try {
    const report = await runBuildValidation(projectInput.value, ccsInPlace);
    renderBuildReport(inspectionView, report);
    sourceValidatedPath = report.success ? projectInput.value : "";
    sourceValidationFailed = !report.success;
    conversionProjectPath = report.validatedProjectPath ?? projectInput.value;
    sourceCleanupPath = report.cleanupPath;
    markStep("project", report.success ? "ready" : "error");
    showStatus(
      report.summary,
      report.success
        ? "源工程验证通过，可以开始转换。"
        : inspection.kind === "ccs"
          ? "普通编译可能没有 Error；严格验证会保留未使用 section，从而暴露转换后仍会参与链接的问题。"
          : "源工程构建失败，请先修复日志中的问题。",
      !report.success,
    );
  } catch (error) {
    sourceValidatedPath = "";
    sourceValidationFailed = false;
    conversionProjectPath = "";
    sourceCleanupPath = null;
    markStep("project", "error");
    showStatus("构建验证无法完成", errorMessage(error), true);
  } finally {
    setBusy(false);
  }
}

async function convertProject(): Promise<void> {
  if (!environmentReady() || !inspection || sourceValidationFailed || !outputInput.value) return;
  if (inspection.kind === "ccs" && sourceValidatedPath !== projectInput.value) {
    showStatus("转换前必须通过 CCS 严格构建验证", "普通编译可能不会报告未使用 section 中的 Error；请先执行严格构建验证。", true);
    return;
  }
  if (inspection.kind === "keil" && sourceValidatedPath !== projectInput.value && !window.confirm("源工程尚未通过真实工具链构建验证，转换结果可能保留原工程中的编译或链接错误。是否仍要继续转换？")) return;
  setBusy(true, `正在生成 ${kindLabel(inspection.targetKind)} 工程`, "复制源码并生成目标工程配置…");
  try {
    const report = await invoke<ConversionReport>("convert_project", {
      request: {
        projectPath: conversionProjectPath || projectInput.value,
        sdkPath: sdkInput.value,
        packPath: packInput.value,
        sysconfigPath: sysconfigInput.value,
        outputPath: outputInput.value,
      },
    });
    const canValidateTarget = report.targetKind === "ccs" ? Boolean(environment?.ccsExecutable) : Boolean(environment?.keilExecutable);
    if (!canValidateTarget) {
      statusView.className = "status success report";
      statusView.replaceChildren(
        textBlock("strong", `转换完成，未执行 ${kindLabel(report.targetKind)} 构建验证`),
        textBlock("span", `${report.device} · 共生成 ${report.generatedFiles.length} 个文件；未配置目标 IDE，可稍后手动构建`),
        textBlock("code", report.outputPath),
        ...(report.warnings.length ? [textBlock("small", report.warnings.join("；"))] : []),
      );
      markStep("output", "complete");
      await discardSourceValidation();
      return;
    }
    showStatus(`转换完成，正在验证 ${kindLabel(report.targetKind)} 工程`, "调用目标工具链进行真实构建…");
    let validation: BuildValidationReport;
    try {
      validation = await runBuildValidation(report.outputPath, false);
    } catch (error) {
      statusView.className = "status error report";
      statusView.replaceChildren(
        textBlock("strong", `转换完成，但无法启动 ${kindLabel(report.targetKind)} 构建验证`),
        textBlock("span", errorMessage(error)),
        textBlock("code", report.outputPath),
      );
      markStep("output", "error");
      await discardSourceValidation();
      return;
    }
    statusView.className = `status ${validation.success ? "success" : "error"} report`;
    statusView.replaceChildren(
      textBlock("strong", validation.success ? `转换与 ${kindLabel(report.targetKind)} 构建验证均通过` : `转换完成，但 ${kindLabel(report.targetKind)} 构建验证失败`),
      textBlock("span", `${report.device} · 共生成 ${report.generatedFiles.length} 个文件 · ${validation.summary}`),
      textBlock("code", report.outputPath),
      ...(report.warnings.length ? [textBlock("small", report.warnings.join("；"))] : []),
    );
    renderBuildReport(statusView, validation);
    markStep("output", validation.success ? "complete" : "error");
    if (validation.cleanupPath) await cleanupValidationCopy(validation.cleanupPath);
    await discardSourceValidation();
  } catch (error) {
    showStatus("转换失败", errorMessage(error), true);
  } finally {
    setBusy(false);
  }
}

function renderInspection(result: ProjectInspection): void {
  ccsBuildMode.disabled = result.kind !== "ccs";
  inspectionView.className = "inspection";
  const details = document.createElement("div");
  details.className = "summary-grid";
  details.append(
    metric("工程名称", result.name),
    metric("目标芯片", result.device),
    metric("转换方向", `${kindLabel(result.kind)} → ${kindLabel(result.targetKind)}`),
    metric("工程文件", String(result.files.length)),
  );
  const preview = result.files.slice(0, 6).map((file) => file.path).join("  ·  ");
  const files = textBlock("p", preview || "没有识别到源文件");
  files.className = "file-preview";
  inspectionView.replaceChildren(details, files);
  if (result.warnings.length) {
    const warnings = textBlock("p", result.warnings.join("；"));
    warnings.className = "warning";
    inspectionView.append(warnings);
  }
}

function renderBuildReport(container: HTMLElement, report: BuildValidationReport): void {
  container.querySelector(".validation-result")?.remove();
  const result = document.createElement("div");
  result.className = `validation-result ${report.success ? "success" : "error"}`;
  result.append(textBlock("strong", report.summary));
  if (report.logPath) result.append(textBlock("code", report.logPath));
  if (!report.success) {
    const excerpt = report.log.trimEnd().split(/\r?\n/).slice(-18).join("\n");
    const errorLog = document.createElement("pre");
    errorLog.className = "error-excerpt";
    errorLog.textContent = excerpt || "构建工具未返回日志。";
    result.append(textBlock("small", "错误附近日志（末尾 18 行）"), errorLog);
  }
  const details = document.createElement("details");
  const summary = document.createElement("summary");
  summary.textContent = "查看完整构建日志";
  const log = document.createElement("pre");
  log.textContent = report.log;
  details.append(summary, log);
  result.append(details);
  container.append(result);
}

async function runBuildValidation(projectPath: string, ccsInPlace: boolean): Promise<BuildValidationReport> {
  const operationId = crypto.randomUUID();
  activeBuildOperation = operationId;
  const panel = document.createElement("div");
  panel.className = "validation-result live-log";
  panel.append(textBlock("strong", "实时构建日志"));
  liveLogView = document.createElement("pre");
  panel.append(liveLogView);
  statusView.append(panel);
  try {
    return await invoke<BuildValidationReport>("validate_project_build", {
      projectPath,
      ccsPath: ccsInput.value,
      keilPath: keilInput.value,
      ccsInPlace,
      searchDepth: Number(toolSearchDepth.value),
      operationId,
    });
  } finally {
    activeBuildOperation = "";
    liveLogView = null;
  }
}

function metric(label: string, value: string): HTMLElement {
  const item = document.createElement("div");
  item.append(textBlock("span", label), textBlock("strong", value));
  return item;
}

function resultDot(): HTMLElement {
  return document.createElement("span");
}

function textBlock(tag: "span" | "strong" | "code" | "small" | "p", text: string): HTMLElement {
  const node = document.createElement(tag);
  node.textContent = text;
  return node;
}

function element<T extends HTMLElement = HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (!node) throw new Error(`缺少 #${id}`);
  return node as T;
}

function kindLabel(kind: ProjectKind): string {
  return kind === "ccs" ? "CCS" : "Keil";
}

function markStep(name: "resource" | "project" | "output", state: "idle" | "ready" | "error" | "complete"): void {
  element(`${name}-step`).dataset.state = state;
  element(`${name}-progress`).dataset.state = state;
}

function setBusy(busy: boolean, title?: string, detail?: string): void {
  document.body.classList.toggle("is-busy", busy);
  document.querySelectorAll<HTMLButtonElement>("button").forEach((button) => {
    button.disabled = busy;
  });
  if (title) {
    showCurrentStatus(title, detail ?? "");
  }
  if (!busy) {
    document.querySelectorAll<HTMLButtonElement>("button").forEach((button) => {
      button.disabled = false;
    });
    updateActionState();
  }
}

function updateActionState(): void {
  detectEnvironmentButton.disabled = appMode === "convert" && !inspection;
  validateSourceButton.disabled = !sourceToolAvailable();
  validateSourceButton.title = inspection && !sourceToolAvailable()
    ? `未配置 ${kindLabel(inspection.kind)}，无法执行源工程构建验证`
    : "";
  configureSysconfigButton.disabled = appMode !== "setup" || !keilSetupReady();
  configureSysconfigButton.title = configureSysconfigButton.disabled
    ? "需要 SDK、Keil 与 SysConfig 路径"
    : "备份并更新 SDK 配置文件和 Keil Tools 菜单";
  const missing = [
    !inspection && "源工程",
    inspection && !environment?.sdkPath && "MSPM0 SDK",
    inspection?.kind === "ccs" && !environment?.packPath && "CMSIS Pack",
    inspection?.kind === "ccs" && !environment?.ccsExecutable && "CCS（严格验证必需）",
    inspection?.kind === "ccs" && environment?.ccsExecutable && sourceValidatedPath !== projectInput.value && !sourceValidationFailed && "CCS 严格构建验证",
    sourceValidationFailed && (inspection?.kind === "ccs" ? "修复严格构建 Error" : "修复构建错误"),
    !outputInput.value && "输出目录",
  ].filter(Boolean);
  convertButton.disabled = missing.length > 0;
  convertCaption.textContent = missing.length
    ? `还需设置：${missing.join("、")}`
    : sourceValidatedPath === projectInput.value
      ? "源工程验证通过，可以开始转换"
      : "可以转换，建议先执行构建验证";
}

function keilSetupReady(found = setupEnvironment): boolean {
  return Boolean(found?.sdkPath && found.keilPath && found.sysconfigPath);
}

function environmentReady(found = environment): boolean {
  return Boolean(found?.sdkPath && (found.projectKind !== "ccs" || (found.packPath && found.ccsExecutable)));
}

function sourceToolAvailable(): boolean {
  if (!inspection || !environment) return false;
  return inspection.kind === "ccs" ? Boolean(environment.ccsExecutable) : Boolean(environment.keilExecutable);
}

async function discardSourceValidation(): Promise<void> {
  if (sourceCleanupPath) await cleanupValidationCopy(sourceCleanupPath);
  sourceValidatedPath = "";
  sourceValidationFailed = false;
  conversionProjectPath = "";
  sourceCleanupPath = null;
  updateActionState();
}

async function cleanupValidationCopy(path: string): Promise<void> {
  try {
    await invoke("cleanup_validation_copy", { path });
  } catch (error) {
    console.warn("清理 CCS 临时验证目录失败", error);
  }
}

function showStatus(title: string, detail = "", error = false): void {
  statusView.className = error ? "status error" : "status muted";
  statusView.replaceChildren(textBlock("strong", title), textBlock("span", detail));
}

function showSetupStatus(title: string, detail = "", error = false): void {
  setupStatusView.className = error ? "status error" : "status muted";
  setupStatusView.replaceChildren(textBlock("strong", title), textBlock("span", detail));
}

function showSettingsStatus(title: string, detail = "", error = false): void {
  settingsStatusView.className = error ? "settings-status error" : "settings-status muted";
  settingsStatusView.replaceChildren(textBlock("strong", title), textBlock("span", detail));
}

function showCurrentStatus(title: string, detail = "", error = false): void {
  if (appMode === "setup") showSetupStatus(title, detail, error);
  else if (appMode === "settings") showSettingsStatus(title, detail, error);
  else showStatus(title, detail, error);
}

function isColorTheme(value: string | undefined): value is ColorTheme {
  return value === "ti-red" || value === "tech-blue" || value === "teal" || value === "violet";
}

function colorThemeLabel(theme: ColorTheme): string {
  return {
    "ti-red": "TI 红",
    "tech-blue": "科技蓝",
    teal: "青绿色",
    violet: "紫色",
  }[theme];
}

function applyColorTheme(theme: ColorTheme): void {
  colorTheme = theme;
  document.body.dataset.colorTheme = theme;
  saveSetting("colorTheme", theme);
  colorThemeButtons.forEach((button) => {
    const selected = button.dataset.colorTheme === theme;
    button.setAttribute("aria-checked", String(selected));
    button.classList.toggle("selected", selected);
  });
  if (appMode === "settings") {
    directionView.textContent = colorThemeLabel(theme);
    showSettingsStatus(`已切换为${colorThemeLabel(theme)}`, "配色已自动保存在本机。");
  }
}

function setting(key: string, fallback = ""): string {
  return localStorage.getItem(`ti-toolbox.${key}`) ?? fallback;
}

function saveSetting(key: string, value: string): void {
  localStorage.setItem(`ti-toolbox.${key}`, value);
}

function errorMessage(error: unknown): string {
  return typeof error === "string" ? error : error instanceof Error ? error.message : JSON.stringify(error);
}
