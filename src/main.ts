import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
// window.confirm / window.alert 在 WebView 里是同步阻塞对话框：它们会冻住整个渲染线程，
// 期间 build-log 事件排不上队、界面也不重绘，而且样式是浏览器默认的、和应用外观不搭。
// 换成 plugin-dialog 的原生对话框，异步、非阻塞，长得也像 Windows 应用该有的样子。
import { open, confirm as askUser, message as tellUser } from "@tauri-apps/plugin-dialog";
import { relaunch } from "@tauri-apps/plugin-process";
import { check } from "@tauri-apps/plugin-updater";
// 准入规则抽在 rules.ts 里：本文件 import 时就会执行 app.innerHTML，Node 下必然抛错，
// 规则留在这儿就一行都测不到。见 src/rules.test.ts。
import {
  BUILD_CANCELLED,
  conversionCaption,
  environmentReady as isEnvironmentReady,
  errorMessage,
  isCancellation,
  isValidated,
  keilSetupReady as isKeilSetupReady,
  kindLabel,
  missingRequirements,
  sourceToolAvailable as isSourceToolAvailable,
  type ConversionState,
} from "./rules";
import "./styles.css";

type ProjectKind = "ccs" | "keil";
type AppMode = "convert" | "setup";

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
  /** 默认位置下发现的全部 CCS 安装。装了多套时用来渲染切换下拉框。 */
  ccsInstallations: CcsInstallation[];
  warnings: string[];
}

interface CcsInstallation {
  /** 安装根目录，选中后直接填进「CCS 安装目录」输入框。 */
  path: string;
  /** 目录名，例如 ccs1281、ccs2100，用作下拉项文本。 */
  name: string;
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
  /** 在源工程里被显式排除出构建（Keil 的 IncludeInBuild=0、CCS 的 excluding）。 */
  excluded: boolean;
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
        <div><strong>TI工具箱</strong><span id="app-version"></span></div>
      </div>

      <nav class="mode-tabs" aria-label="功能切换">
        <button id="mode-convert" data-mode="convert" aria-pressed="true">
          <span><strong>工程互转</strong><small>CCS ↔ Keil</small></span>
        </button>
        <button id="mode-setup" data-mode="setup" aria-pressed="false">
          <span><strong>一键配置环境</strong><small>Keil TI 工具链</small></span>
        </button>
      </nav>

      <div class="sidebar-actions">
        <button id="check-update"><span aria-hidden="true">↑</span>检查更新</button>
        <button id="show-resources"><span aria-hidden="true">?</span>教程与资源</button>
        <button id="show-about"><span aria-hidden="true">i</span>关于作者与项目</button>
      </div>
      <div class="local-note"><span></span><strong>所有操作均在本机完成</strong></div>
    </aside>

    <section class="app-workspace" id="app-workspace">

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

    <dialog class="about-dialog" id="resources-dialog" aria-labelledby="resources-title">
      <h2 id="resources-title">教程与资源</h2>
      <div class="about-links">
        <button type="button" id="tutorial-bilibili"><strong>哔哩哔哩视频教程</strong><span>www.bilibili.com/video/BV1uB376hEBL</span></button>
        <button type="button" id="tutorial-douyin"><strong>抖音视频教程</strong><span>v.douyin.com/hlehfwTYdcM</span></button>
        <button type="button" id="resource-feishu"><strong>飞书资源文档</strong><span>my.feishu.cn/wiki/W2SXwSM0YiE7WykFMSlcrPqCnMg</span></button>
      </div>
      <form method="dialog"><button value="close">关闭</button></form>
    </dialog>

    <header class="workspace-header" id="workspace-header">
      <div>
        <h1 id="hero-title">CCS ↔ Keil 工程互转</h1>
      </div>
      <div class="direction-box">
        <small id="hero-side-label">当前方向</small>
        <strong id="direction">等待识别工程</strong>
      </div>
    </header>

    <main class="workspace-content">
      <!-- 没有 role 的话，div 上的 aria-label 会被读屏软件忽略；两个按钮的选中态原先只体现在
           .active 这个 class 上，读屏软件同样看不见，两个按钮听起来一模一样。 -->
      <div class="segmented conversion-only" role="group" aria-label="转换方向">
        <button type="button" id="direction-ccs" aria-pressed="false">CCS → Keil</button>
        <button type="button" id="direction-keil" aria-pressed="false">Keil → CCS</button>
      </div>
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
              <div class="path-control"><input id="project-path" placeholder="CCS 目录含 .cproject；Keil 目录含 .uvprojx" /><button id="pick-project">选择工程</button></div>
            </label>
            <div class="build-mode">
              <label>
                <span>CCS 验证方式</span>
                <select id="ccs-build-mode">
                  <option value="temporary">临时目录验证（推荐，不修改原工程）</option>
                  <option value="in-place">原工程直接构建（更新 Debug/SysConfig）</option>
                </select>
              </label>
              <p><strong class="build-recommendation">CCS → Keil 必须通过严格验证</strong>；Keil → CCS 可按需验证。<br />这个选项只对 CCS 工程有效：Keil 验证由 UV4 在源工程目录内直接构建，开始前会再次确认。</p>
            </div>
            <div class="inspection empty" id="inspection">请先选择工程，工具会自动识别转换方向。</div>
          </section>

          <section class="workflow-section" id="output-step" data-state="idle">
            <header class="section-title">
              <div><h2>设置输出目录</h2><p>只允许使用空目录</p></div>
            </header>
            <label>
              <span>目标工程目录</span>
              <div class="path-control"><input id="output-path" placeholder="请选择不存在或完全空白的目录" /><button id="pick-output">选择目录</button></div>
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
            <div class="field">
              <!-- 用 for/id 显式关联，而不是把 input 包在 label 里：包裹型 label 的
                   可访问名取整个子树的文本，会把「浏览」按钮和下面那行长提示一起念进去，
                   #pack-path 的可访问名会变成「CMSIS Pack（CCS → Keil 必需） 浏览
                   常见位置：D:\Keil_v5\ARM\Packs\...，也可选择 .pack/.pdsc 文件。」。
                   长提示改用 aria-describedby 挂上去，五个「浏览」按钮各自给 aria-label
                   ——否则读屏里它们全叫「浏览」，分不出是哪一个。 -->
              <label for="sdk-path">MSPM0 SDK 根目录（必需）</label>
              <div class="path-control"><input id="sdk-path" placeholder="包含 .metadata/product.json 的目录" /><button id="pick-sdk" aria-label="浏览选择 MSPM0 SDK 根目录">浏览</button></div>
            </div>
            <div class="field">
              <label for="pack-path" id="pack-label">CMSIS Pack（CCS → Keil 必需）</label>
              <div class="path-control"><input id="pack-path" aria-describedby="pack-hint" placeholder="例如 D:\\Keil_v5\\ARM\\Packs\\TexasInstruments\\MSPM0G1X0X_G3X0X_DFP\\1.3.1" /><button id="pick-pack" aria-label="浏览选择 CMSIS Pack">浏览</button></div>
              <small class="field-hint" id="pack-hint">常见位置：D:\\Keil_v5\\ARM\\Packs\\TexasInstruments\\MSPM0G1X0X_G3X0X_DFP\\1.3.1，也可选择 .pack/.pdsc 文件。</small>
            </div>
            <div class="field conversion-only-field">
              <label for="ccs-path">CCS 安装目录（CCS → Keil 必需）</label>
              <div class="path-control"><input id="ccs-path" placeholder="例如 D:\\ti\\ccs2100\\ccs\\theia" /><button id="pick-ccs" aria-label="浏览选择 CCS 安装目录">浏览</button></div>
              <!-- 装了多套 CCS 时才显示。自动检测是「先找到先用」不按版本挑，
                   而 CCS 12 建的工程通常还得用 CCS 12 打开——既然扫的时候已经把它们
                   都找出来了，就直接让用户选，比丢一句「请手动指定」有用。 -->
              <div class="ccs-picker" id="ccs-picker" hidden>
                <label for="ccs-choice">检测到多套 CCS，切换：</label>
                <select id="ccs-choice"></select>
              </div>
            </div>
            <div class="field">
              <label for="keil-path" id="keil-label">Keil 安装目录（可选）</label>
              <div class="path-control"><input id="keil-path" aria-describedby="keil-hint" placeholder="例如 D:\\Keil_v5" /><button id="pick-keil" aria-label="浏览选择 Keil 安装目录">浏览</button></div>
              <small class="field-hint" id="keil-hint">常见安装位置：D:\\Keil_v5。</small>
            </div>
            <div class="field">
              <label for="sysconfig-path" id="sysconfig-label">SysConfig 根目录（可选）</label>
              <div class="path-control"><input id="sysconfig-path" placeholder="需包含 sysconfig_gui.bat 与 sysconfig_cli.bat" /><button id="pick-sysconfig" aria-label="浏览选择 SysConfig 根目录">浏览</button></div>
            </div>
            <label class="search-depth-field">
              <span>工具目录向下搜索层级</span>
              <small class="field-hint">只作用于你在上面填写的目录；留空时会按已知布局搜索各盘的 <code>\ti</code> 和 <code>\Keil_v5</code>。</small>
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

    </main>

    <div class="workspace-resizer" id="workspace-resizer" role="separator" aria-label="调整左右面板宽度" aria-orientation="vertical" tabindex="0"></div>

    <section class="terminal-panel" aria-label="运行日志">
      <header>
        <div><span class="log-dot"></span><strong id="log-title">转换与构建日志</strong></div>
        <div class="terminal-actions">
          <button type="button" id="cancel-build" hidden>取消构建</button>
          <button type="button" id="clear-log">清空</button>
        </div>
      </header>
      <!-- aria-live 原本是 polite：一次 CCS 全量构建有几万行，读屏软件会把它们一行不落地念完，
           期间用户什么也听不见、什么也做不了。构建结果由 #status 那个 role="status" 区域播报，
           这里改成 role="log" + aria-live="off"：需要时可以自己 Tab 过来翻，但不主动打断。 -->
      <pre id="terminal-log" role="log" aria-live="off" aria-label="构建日志" tabindex="0">READY  等待操作</pre>
      <button type="button" id="log-follow" class="log-follow" hidden>↓ 回到最新</button>
      <footer><span><i></i><b id="terminal-state">就绪</b></span><span id="terminal-context">CCS ↔ Keil</span><span>本机操作</span></footer>
    </section>

    </section>
  </div>
`;

const sdkInput = element<HTMLInputElement>("sdk-path");
const packInput = element<HTMLInputElement>("pack-path");
const ccsInput = element<HTMLInputElement>("ccs-path");
const ccsPicker = element<HTMLElement>("ccs-picker");
const ccsChoice = element<HTMLSelectElement>("ccs-choice");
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
const heroTitle = element<HTMLElement>("hero-title");
const heroSideLabel = element<HTMLElement>("hero-side-label");
const resourceTitle = element<HTMLElement>("resource-title");
const packLabel = element<HTMLElement>("pack-label");
const keilLabel = element<HTMLElement>("keil-label");
const sysconfigLabel = element<HTMLElement>("sysconfig-label");
const aboutDialog = element<HTMLDialogElement>("about-dialog");
const resourcesDialog = element<HTMLDialogElement>("resources-dialog");
const terminalLog = element<HTMLPreElement>("terminal-log");
const cancelBuildButton = element<HTMLButtonElement>("cancel-build");
const logFollowButton = element<HTMLButtonElement>("log-follow");
const terminalState = element<HTMLElement>("terminal-state");
const terminalContext = element<HTMLElement>("terminal-context");
const logTitle = element<HTMLElement>("log-title");
const workspace = element<HTMLElement>("app-workspace");
const workspaceHeader = element<HTMLElement>("workspace-header");
const workspaceResizer = element<HTMLElement>("workspace-resizer");

// 下面几个是 rules.ts 里纯函数的薄封装：把模块级的可变状态读出来喂给它们。
// 规则本身在 rules.ts 里（可测），这里只负责「当前状态是什么」。
function environmentReady(found = environment): boolean {
  return isEnvironmentReady(found);
}

function keilSetupReady(found = setupEnvironment): boolean {
  return isKeilSetupReady(found);
}

function sourceToolAvailable(): boolean {
  return isSourceToolAvailable(inspection, environment);
}

/// 把当前散落在各处的状态收成一个快照，交给 rules.ts 判断准入。
function conversionState(): ConversionState {
  return {
    inspection,
    environment,
    projectPath: projectInput.value,
    validatedPath: sourceValidatedPath,
    validationFailed: sourceValidationFailed,
    outputPath: outputInput.value,
  };
}

/// 便携版更新时引导用户去的地址。必须在 open_external_link 的白名单里，见 src-tauri/src/lib.rs。
const RELEASES_LATEST_URL = "https://github.com/zuoliangyu/ti-toolbox/releases/latest";

let environment: EnvironmentDiscovery | null = null;
let setupEnvironment: KeilEnvironmentDiscovery | null = null;
let inspection: ProjectInspection | null = null;
let selectedProjectKind: ProjectKind | null = null;
const savedMode = setting("mode", "convert");
let appMode: AppMode = savedMode === "setup" ? "setup" : "convert";
let sourceValidatedPath = "";
let sourceValidationFailed = false;
let conversionProjectPath = "";
let sourceCleanupPath: string | null = null;
/// 实时日志只接收这个 id 的 chunk。构建结束后**不清空**——见 build-log 的监听。
let logOperation = "";
/// 当前可取消的构建；没有构建在跑时是空串。
let runningBuild = "";
/// 同一时刻只允许跑一个会改状态的动作，见 [`exclusive`]。
let running = false;

sdkInput.value = setting("sdkPath");
packInput.value = setting("packPath");
ccsInput.value = setting("ccsPath");
keilInput.value = setting("keilPath");
sysconfigInput.value = setting("sysconfigPath");
toolSearchDepth.value = setting("toolSearchDepth", "2");

void getVersion()
  .then((version) => {
    element("app-version").textContent = `v${version}`;
    element("about-title").textContent = `关于 TI工具箱 v${version}`;
  })
  .catch(() => {
    element("app-version").textContent = "";
  });

void listen<[string, string]>("build-log", ({ payload: [operationId, chunk] }) => {
  // 只比对 id，不管构建是否已经结束：invoke 的 Promise resolve 之后，最后几个 chunk
  // 往往还排在事件队列里。原先在 finally 里立刻把标记清掉，于是构建收尾前那几行
  // ——常常正是报错那几行——永远进不了实时日志。下一次构建换了新 id，
  // 上一次的迟到事件自然就被丢掉了。
  if (operationId !== logOperation) return;
  appendToLog(chunk);
});

modeConvertButton.addEventListener("click", exclusive(() => setMode("convert")));
modeSetupButton.addEventListener("click", exclusive(() => setMode("setup")));
element("direction-ccs").addEventListener("click", exclusive(() => selectProjectKind("ccs")));
element("direction-keil").addEventListener("click", exclusive(() => selectProjectKind("keil")));
element("clear-log").addEventListener("click", clearLog);
logFollowButton.addEventListener("click", () => {
  scrollLogToBottom();
  updateLogFollowState();
});
// 用户自己滚动时立刻更新按钮的显隐，不用等下一帧日志刷新。
terminalLog.addEventListener("scroll", updateLogFollowState);

// 分隔条的位置是拖动那一刻算出来的固定像素值，写死在内联样式里。窗口从最大化
// 还原之后，这个值可能已经超过新的可用宽度——终端面板被挤成 0 宽、分隔条跑到
// 视口外，而 body 是 overflow:hidden，根本够不着它。窗口尺寸变了就重新钳一次。
window.addEventListener("resize", () => {
  setWorkspacePanelWidth(workspaceHeader.getBoundingClientRect().width);
});
cancelBuildButton.addEventListener("click", cancelRunningBuild);
element("check-update").addEventListener("click", exclusive(() => checkForUpdates(true)));
element("show-resources").addEventListener("click", () => resourcesDialog.showModal());
element("show-about").addEventListener("click", () => aboutDialog.showModal());
element("tutorial-bilibili").addEventListener("click", () => void openExternalLink("https://www.bilibili.com/video/BV1uB376hEBL/"));
element("tutorial-douyin").addEventListener("click", () => void openExternalLink("https://v.douyin.com/hlehfwTYdcM/"));
element("resource-feishu").addEventListener("click", () => void openExternalLink("https://my.feishu.cn/wiki/W2SXwSM0YiE7WykFMSlcrPqCnMg?from=from_copylink"));
element("author-bilibili").addEventListener("click", () => void openExternalLink("https://space.bilibili.com/27619688"));
element("project-github").addEventListener("click", () => void openExternalLink("https://github.com/zuoliangyu/ti-toolbox"));

workspaceResizer.addEventListener("pointerdown", (event) => {
  workspaceResizer.setPointerCapture(event.pointerId);
  document.body.classList.add("is-resizing");
});
workspaceResizer.addEventListener("pointermove", (event) => {
  if (!workspaceResizer.hasPointerCapture(event.pointerId)) return;
  setWorkspacePanelWidth(event.clientX - workspace.getBoundingClientRect().left);
});
workspaceResizer.addEventListener("pointerup", (event) => {
  workspaceResizer.releasePointerCapture(event.pointerId);
  document.body.classList.remove("is-resizing");
});
workspaceResizer.addEventListener("pointercancel", () => document.body.classList.remove("is-resizing"));
workspaceResizer.addEventListener("keydown", (event) => {
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
  event.preventDefault();
  setWorkspacePanelWidth(workspaceHeader.getBoundingClientRect().width + (event.key === "ArrowLeft" ? -20 : 20));
});

element("pick-sdk").addEventListener("click", exclusive(async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: sdkInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    sdkInput.value = selected;
    saveSetting("sdkPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
}));

element("pick-pack").addEventListener("click", exclusive(async () => {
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
}));

element("pick-ccs").addEventListener("click", exclusive(async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: ccsInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    ccsInput.value = selected;
    saveSetting("ccsPath", selected);
    environment = null;
    if (inspection) await detectEnvironment();
  }
}));

element("pick-keil").addEventListener("click", exclusive(async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: keilInput.value || undefined });
  if (typeof selected === "string") {
    await discardSourceValidation();
    keilInput.value = selected;
    saveSetting("keilPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
}));

element("pick-sysconfig").addEventListener("click", exclusive(async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: sysconfigInput.value || undefined });
  if (typeof selected === "string") {
    sysconfigInput.value = selected;
    saveSetting("sysconfigPath", selected);
    environment = null;
    setupEnvironment = null;
    if (inspection || appMode === "setup") await detectEnvironment();
  }
}));

toolSearchDepth.addEventListener("change", exclusive(async () => {
  await discardSourceValidation();
  saveSetting("toolSearchDepth", toolSearchDepth.value);
  environment = null;
  setupEnvironment = null;
  if (inspection || appMode === "setup") await detectEnvironment();
}));

// 切换 CCS 就是往输入框里填一个路径再重新检测，走和「浏览」完全相同的通路。
ccsChoice.addEventListener("change", exclusive(async () => {
  const chosen = ccsChoice.value;
  if (!chosen) return;
  await discardSourceValidation();
  ccsInput.value = chosen;
  saveSetting("ccsPath", chosen);
  environment = null;
  if (inspection) await detectEnvironment();
}));

const environmentPathInputs: Array<[HTMLInputElement, string]> = [
  [sdkInput, "sdkPath"],
  [packInput, "packPath"],
  [ccsInput, "ccsPath"],
  [keilInput, "keilPath"],
  [sysconfigInput, "sysconfigPath"],
];
environmentPathInputs.forEach(([input, storageKey]) => {
  input.addEventListener("input", () => {
    environment = null;
    setupEnvironment = null;
    markStep("resource", "idle");
    updateActionState();
  });
  input.addEventListener("change", async () => {
    input.value = input.value.trim();
    saveSetting(storageKey, input.value);
    await discardSourceValidation();
  });
});

projectInput.addEventListener("input", () => {
  selectedProjectKind = null;
  renderProjectKindSelection(null);
  inspection = null;
  environment = null;
  markStep("project", "idle");
  markStep("resource", "idle");
  updateActionState();
});
projectInput.addEventListener("change", () => {
  projectInput.value = projectInput.value.trim();
});
outputInput.addEventListener("input", () => {
  markStep("output", outputInput.value.trim() ? "ready" : "idle");
  updateActionState();
});
outputInput.addEventListener("change", () => {
  outputInput.value = outputInput.value.trim();
  showStatus(
    outputInput.value ? "输出目录已设置" : "尚未设置输出目录",
    outputInput.value ? "目标工程将写入指定的空目录。" : "请输入或选择一个不存在或完全空白的目录。",
    !outputInput.value,
  );
  updateActionState();
});

element("pick-project").addEventListener("click", exclusive(async () => {
  selectedProjectKind = null;
  renderProjectKindSelection(null);
  await pickProject();
}));

async function pickProject(): Promise<void> {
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
}

element("pick-output").addEventListener("click", exclusive(async () => {
  const selected = await open({ directory: true, multiple: false, defaultPath: outputInput.value || undefined });
  if (typeof selected === "string") {
    outputInput.value = selected;
    markStep("output", "ready");
    showStatus("输出目录已设置", "目标工程将写入所选空目录。");
    updateActionState();
  }
}));

element("inspect-project").addEventListener("click", exclusive(inspectProject));
detectEnvironmentButton.addEventListener("click", exclusive(detectEnvironment));
configureSysconfigButton.addEventListener("click", exclusive(configureKeilSysconfig));
packDownloadButton.addEventListener("click", openPackDownload);
validateSourceButton.addEventListener("click", exclusive(validateSourceProject));
ccsBuildMode.addEventListener("change", exclusive(discardSourceValidation));
convertButton.addEventListener("click", exclusive(convertProject));
setWorkspacePanelWidth(workspaceHeader.getBoundingClientRect().width);
// 启动序列也走同一把锁：界面一出来用户就点一下，否则会和初始的环境检测撞上。
// 但更新检查必须留在锁外——它要连 GitHub，网络不通时 check() 会卡几十秒到几分钟，
// 而 exclusive 命中 running 时是直接 return（不排队、不提示），非手动路径的
// checkForUpdates 又不调 setBusy。放锁里的话，这段时间用户点「选择工程 / 解析 /
// 自动检测 / 开始转换」全部毫无反应，按钮连灰都不灰，看上去就是程序卡死了。
exclusive(async () => {
  await setMode(appMode);
})();
void checkForUpdates();

/// 把一个会改状态的动作包成「同一时刻只跑一个」。
///
/// 光靠 setBusy 里的 disabled 不够：按钮从被点击到 setBusy(true) 生效之间还有一段
/// 可点的窗口——inspectProject 先 `await discardSourceValidation()`，各个 pick-* 先
/// `await open()` 等用户在文件对话框里选完。这段时间里再点一下，就会同时跑两份，
/// 互相覆盖 inspection/environment，还会漏掉一个临时验证目录。
function exclusive(action: () => Promise<void>): () => void {
  return () => {
    if (running) return;
    running = true;
    void (async () => {
      try {
        await action();
      } finally {
        running = false;
        updateActionState();
      }
    })();
  };
}

/// 终端面板至少要留出的宽度。和 styles.css 里 .terminal-panel 的 min-width 对应。
const MIN_TERMINAL_WIDTH = 320;

function setWorkspacePanelWidth(width: number): void {
  const min = 300;
  const max = Math.max(min, workspace.clientWidth - MIN_TERMINAL_WIDTH);
  const value = Math.min(max, Math.max(min, width));
  workspace.style.setProperty("--workspace-panel-width", `${value}px`);
  workspaceResizer.setAttribute("aria-valuemin", String(min));
  workspaceResizer.setAttribute("aria-valuemax", String(max));
  workspaceResizer.setAttribute("aria-valuenow", String(Math.round(value)));
}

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
    // 便携版没有安装器，updater 拉下来的是 NSIS 安装包，装不到当前目录上；原先照样往下走，
    // 结果是下载完在替换文件这一步失败，用户既没更新成，也不知道该去哪儿拿新版。
    if (await isPortableInstall()) {
      const openPage = await askUser(
        `发现新版本 ${update.version}\n\n更新内容：\n${notes}\n\n当前是便携版，无法自动更新。是否打开发布页下载新版压缩包？`,
        { title: "发现新版本", kind: "info", okLabel: "打开下载页", cancelLabel: "以后再说" },
      );
      if (openPage) await openExternalLink(RELEASES_LATEST_URL);
      return;
    }
    const install = await askUser(
      `发现新版本 ${update.version}\n\n更新内容：\n${notes}\n\n是否立即下载并安装？`,
      { title: "发现新版本", kind: "info", okLabel: "立即更新", cancelLabel: "以后再说" },
    );
    if (!install) return;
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

/// 便携版（zip 解压出来的）目录里只有 exe，没有 NSIS 写下的 uninstall.exe。
/// 判断失败时按「已安装」处理，也就是保持原来的自动更新行为。
async function isPortableInstall(): Promise<boolean> {
  try {
    return await invoke<boolean>("is_portable_install");
  } catch (error) {
    console.warn("无法判断安装方式", error);
    return false;
  }
}

async function openExternalLink(url: string): Promise<void> {
  try {
    await invoke("open_external_link", { url });
  } catch (error) {
    await tellUser(errorMessage(error), { title: "无法打开链接", kind: "error" });
  }
}

function renderProjectKindSelection(kind: ProjectKind | null): void {
  element("direction-ccs").setAttribute("aria-pressed", String(kind === "ccs"));
  element("direction-keil").setAttribute("aria-pressed", String(kind === "keil"));
}

async function selectProjectKind(kind: ProjectKind): Promise<void> {
  selectedProjectKind = kind;
  renderProjectKindSelection(kind);
  if (projectInput.value) await inspectProject();
  else await pickProject();
}

async function setMode(mode: AppMode): Promise<void> {
  appMode = mode;
  saveSetting("mode", mode);
  document.body.dataset.mode = mode;
  modeConvertButton.setAttribute("aria-pressed", String(mode === "convert"));
  modeSetupButton.setAttribute("aria-pressed", String(mode === "setup"));
  logTitle.textContent = mode === "setup" ? "环境配置日志" : "转换与构建日志";
  terminalContext.textContent = mode === "setup" ? "Keil Tools" : "CCS ↔ Keil";
  if (mode === "setup") {
    heroTitle.textContent = "一键配置 Keil TI 环境";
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
    heroTitle.textContent = "CCS ↔ Keil 工程互转";
    heroSideLabel.textContent = "当前方向";
    directionView.textContent = inspection
      ? `${kindLabel(inspection.kind)} → ${kindLabel(inspection.targetKind)}`
      : "等待识别工程";
    directionView.classList.toggle("ready", Boolean(inspection));
    resourceTitle.textContent = "开发环境";
    packLabel.textContent = "CMSIS Pack（CCS → Keil 必需）";
    keilLabel.textContent = "Keil 安装目录（可选）";
    sysconfigLabel.textContent = "SysConfig 根目录（可选）";
    if (environment) {
      renderEnvironment(environment);
      // renderEnvironment 只画面板，步骤条留给调用方——不补这一行，第 2 步会一直停在
      // 从 setup 模式带回来的状态上，出现「进度条显示已完成、下面却写着还需设置」。
      markStep("resource", environmentReady() ? "ready" : "error");
    } else if (inspection && projectInput.value) {
      // detectKeilEnvironment 会无条件把 environment 清成 null（它和转换模式共用那几个
      // 输入框，清空是有意的失效标记）。但切回来时不重新检测的话，用户明明已经走完
      // 「选工程 → 检测通过 → 严格验证通过」，去 setup 页看一眼回来，转换和构建验证
      // 双双变灰，还要手动再点一次本来就是秒级的自动检测。
      await detectEnvironment();
    } else {
      resourceResult.className = "inline-result muted resource-result";
      resourceResult.replaceChildren(
        resultDot(),
        textBlock("p", "解析工程后可自动检测 SDK、Pack、CCS、Keil 与 SysConfig。"),
        packDownloadButton,
      );
      packDownloadButton.hidden = true;
      markStep("resource", "idle");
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
        projectKind: inspection.kind,
        sdkPath: sdkInput.value,
        packPath: packInput.value,
        ccsPath: ccsInput.value,
        keilPath: keilInput.value,
        sysconfigPath: sysconfigInput.value,
        searchDepth: Number(toolSearchDepth.value),
      },
    });
    const replaced = [
      ["MSPM0 SDK", applyDiscoveredPath(sdkInput, "sdkPath", environment.sdkPath)],
      ["CMSIS Pack", applyDiscoveredPath(packInput, "packPath", environment.packPath)],
      ["CCS", applyDiscoveredPath(ccsInput, "ccsPath", environment.ccsPath)],
      ["Keil", applyDiscoveredPath(keilInput, "keilPath", environment.keilPath)],
      ["SysConfig", applyDiscoveredPath(sysconfigInput, "sysconfigPath", environment.sysconfigPath)],
    ] as const;
    notePathReplacements(environment, replaced);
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
    notePathReplacements(setupEnvironment, [
      ["MSPM0 SDK", applyDiscoveredPath(sdkInput, "sdkPath", setupEnvironment.sdkPath)],
      ["Keil", applyDiscoveredPath(keilInput, "keilPath", setupEnvironment.keilPath)],
      ["SysConfig", applyDiscoveredPath(sysconfigInput, "sysconfigPath", setupEnvironment.sysconfigPath)],
    ]);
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

/// 装了多套 CCS 时把它们渲染成下拉项；只有一套（或一套都没有）时整块隐藏。
function renderCcsPicker(found: EnvironmentDiscovery): void {
  const installations = found.ccsInstallations ?? [];
  ccsPicker.hidden = installations.length < 2;
  if (ccsPicker.hidden) {
    ccsChoice.replaceChildren();
    return;
  }
  // 当前选中的是哪一套：用输入框里的路径去前缀匹配，匹配不上就留空表示「自定义」。
  const current = ccsInput.value.trim().toLowerCase().replace(/\//g, "\\");
  const options = installations.map((item) => {
    const option = document.createElement("option");
    option.value = item.path;
    option.textContent = item.name;
    return option;
  });
  const matched = installations.find((item) =>
    current.startsWith(item.path.toLowerCase().replace(/\//g, "\\")),
  );
  if (!matched) {
    const custom = document.createElement("option");
    custom.value = "";
    custom.textContent = "（手动指定）";
    options.unshift(custom);
  }
  ccsChoice.replaceChildren(...options);
  ccsChoice.value = matched ? matched.path : "";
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
  renderCcsPicker(found);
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
  if (!(await askUser(message, { title: "确认配置 Keil TI 环境", kind: "warning", okLabel: "继续配置", cancelLabel: "取消" }))) return;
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
    // 必须走 showCurrentStatus：#status 在 .conversion-panel.conversion-only 里，
    // setup 模式下被 CSS `display: none !important` 整块隐藏，写进去界面毫无变化，
    // aria-live 在 display:none 下也不会播报——而这个按钮在 setup 模式下恰恰是可见的。
    showCurrentStatus("无法打开 Pack 下载页", errorMessage(error), true);
  }
}

/// 把 applyDiscoveredPath 报告的替换汇总成一条警告，挂进本次检测结果里。
///
/// 自动检测覆盖掉用户手填的路径本身是合理行为（用户填的那个校验没过），但必须让
/// 用户看见——否则他会以为工具用的就是自己指定的那套 SDK。
function notePathReplacements(
  target: { warnings: string[] },
  entries: ReadonlyArray<readonly [string, string | null]>,
): void {
  const replaced = entries.filter(([, previous]) => previous);
  if (!replaced.length) return;
  target.warnings = [
    ...target.warnings,
    `已用自动检测结果替换你填写的路径：${replaced
      .map(([label, previous]) => `${label}（原为 ${previous}）`)
      .join("、")}。若要坚持使用原路径，请确认它确实有效后重新填写。`,
  ];
}

/// 把后端检测到的路径写回输入框，并在「悄悄改掉了用户填的东西」时留下痕迹。
///
/// 后端 discover_* 的逻辑是「用户给的校验不过 → 忽略 → 回退默认根」，回退成功时
/// 一条警告都不产生。装了两套 SDK 的用户特意粘贴 E:\ti\mspm0_sdk_2_03，输入框会
/// 瞬间被改成 C:\ti\mspm0_sdk_2_10，卡片还是绿的「已就绪」——生成的工程 include
/// 全指向另一套 SDK，编译时才炸。
///
/// 返回被替换掉的旧值，交给调用方汇总成提示。
function applyDiscoveredPath(
  input: HTMLInputElement,
  storageKey: string,
  value: string | null,
): string | null {
  const previous = input.value.trim();
  if (!value) {
    // 后端没找到，而输入框里还留着（多半是 localStorage 恢复的）旧路径：
    // 标出来，否则界面上一边填着路径、一边红着「未找到」，看着自相矛盾。
    input.setAttribute("aria-invalid", previous ? "true" : "false");
    input.classList.toggle("is-stale", Boolean(previous));
    return null;
  }
  input.removeAttribute("aria-invalid");
  input.classList.remove("is-stale");
  input.value = value;
  saveSetting(storageKey, value);
  // 路径比较不区分大小写：Windows 上 D:\ti 和 d:\TI 是同一个目录。
  const replaced = previous && previous.toLowerCase() !== value.toLowerCase();
  return replaced ? previous : null;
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
    inspection = await invoke<ProjectInspection>("inspect_project", {
      projectPath: projectInput.value,
      projectKind: selectedProjectKind,
    });
    selectedProjectKind = inspection.kind;
    renderInspection(inspection);
    // 选中态只用 aria-pressed 表达，样式跟着它走（和上面的 .mode-tabs 一个路子），
    // 免得视觉高亮和无障碍状态各记一份、迟早对不上。
    renderProjectKindSelection(inspection.kind);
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
    renderProjectKindSelection(selectedProjectKind);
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
  // Keil 没有临时副本这一档：UV4 直接在源工程里构建，会写 Objects/Listings，还会在工程
  // 目录留下 ti-toolbox-keil-build.log。原先只有 CCS in-place 会弹确认，Keil 路径悄无声息，
  // 而下拉框那时还灰着显示「临时目录验证（推荐，不修改原工程）」，和实际行为正好相反。
  const buildsInPlace = inspection.kind === "keil" || ccsInPlace;
  if (buildsInPlace) {
    const message =
      inspection.kind === "keil"
        ? "Keil 构建验证会调用 UV4 在源工程目录内直接构建，写入 Objects、Listings 等构建产物，并留下一个构建日志文件。是否继续？"
        : "原工程直接构建会执行 CCS Clean + Full Build，并更新源工程的 Debug、SysConfig 等构建产物。是否继续？";
    if (
      !(await askUser(message, {
        title: "确认在原工程上构建",
        kind: "warning",
        okLabel: "继续构建",
        cancelLabel: "取消",
      }))
    ) {
      return;
    }
  }
  // 上一轮验证留下的临时副本要先删掉：下面会用新的 cleanupPath 覆盖 sourceCleanupPath，
  // 旧路径一旦被覆盖就再没人认领它了，连着验证几次就在 %TEMP% 里堆一串工程副本。
  await discardSourceValidation();
  setBusy(true, `正在执行 ${kindLabel(inspection.kind)} 构建验证`, inspection.kind === "ccs" ? `${ccsInPlace ? "在原工程" : "在临时副本"}执行 Clean + Full Build，再关闭未使用 section 消除进行严格链接…` : "调用 Keil 构建源工程…");
  try {
    const report = await runBuildValidation(projectInput.value, inspection.kind, ccsInPlace);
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
    // 取消不是失败：临时副本已由后端的 ScopedDir 在退出时删掉，界面只要退回未验证状态。
    if (isCancellation(error)) {
      markStep("project", "idle");
      showStatus("构建验证已取消", "源工程仍是未验证状态，可以调整设置后重新验证。");
    } else {
      markStep("project", "error");
      showStatus("构建验证无法完成", errorMessage(error), true);
    }
  } finally {
    setBusy(false);
  }
}

async function convertProject(): Promise<void> {
  // 走和按钮禁用态同一份判据，不再手写一份平行的 if 链——原先那份和
  // missingRequirements 并不等价（少了 ccsExecutable 和 validationFailed 两个前置），
  // 于是 rules.test.ts 测的是按钮灰不灰，真正拦住转换的却是另一段代码。
  const state = conversionState();
  const missing = missingRequirements(state);
  if (missing.length) {
    showStatus("还不能开始转换", `请先完成：${missing.join("、")}`, true);
    return;
  }
  if (!inspection) return;
  if (
    inspection.kind === "keil" &&
    !isValidated(state) &&
    !(await askUser("源工程尚未通过真实工具链构建验证，转换结果可能保留原工程中的编译或链接错误。是否仍要继续转换？", {
      title: "源工程未经验证",
      kind: "warning",
      okLabel: "仍要转换",
      cancelLabel: "取消",
    }))
  ) {
    return;
  }
  setBusy(true, `正在生成 ${kindLabel(inspection.targetKind)} 工程`, "复制源码并生成目标工程配置…");
  try {
    const report = await invoke<ConversionReport>("convert_project", {
      request: {
        projectPath: conversionProjectPath || projectInput.value,
        projectKind: inspection.kind,
        sdkPath: sdkInput.value,
        packPath: packInput.value,
        sysconfigPath: sysconfigInput.value,
        outputPath: outputInput.value,
        // 后端会独立复核这条规则（CCS → Keil 必须先过严格验证），不只靠上面那两处
        // if。这里如实告诉它源工程验没验过。
        sourceValidated: sourceValidatedPath === projectInput.value,
      },
    });
    const canValidateTarget = report.targetKind === "ccs" ? Boolean(environment?.ccsExecutable) : Boolean(environment?.keilExecutable);
    if (!canValidateTarget) {
      // 「转换完成但没验证」不能用绿色：和「转换与构建验证均通过」长得一模一样，
      // 而这个工具的价值恰恰在于后者。用琥珀色如实表达「做完了，但没验过」。
      statusView.className = "status warning report";
      statusView.replaceChildren(
        textBlock("strong", `转换完成，未执行 ${kindLabel(report.targetKind)} 构建验证`),
        textBlock("span", `${report.device} · 共生成 ${report.generatedFiles.length} 个文件；未配置目标 IDE，可稍后手动构建`),
        textBlock("code", report.outputPath),
        ...(report.warnings.length ? [textBlock("small", report.warnings.join("；"))] : []),
      );
      appendLog(`DONE   ${kindLabel(report.sourceKind)} → ${kindLabel(report.targetKind)} 转换完成，未执行目标构建验证`);
      markStep("output", "cancelled");
      await discardSourceValidation();
      return;
    }
    showStatus(`转换完成，正在验证 ${kindLabel(report.targetKind)} 工程`, "调用目标工具链进行真实构建…");
    let validation: BuildValidationReport;
    try {
      validation = await runBuildValidation(report.outputPath, report.targetKind, false);
    } catch (error) {
      // 工程已经生成好了，只是没验证成。取消属于用户的主动选择，不该报成红色失败。
      const cancelled = isCancellation(error);
      statusView.className = `status ${cancelled ? "warning" : "error"} report`;
      statusView.replaceChildren(
        textBlock("strong", cancelled ? `转换完成，已取消 ${kindLabel(report.targetKind)} 构建验证` : `转换完成，但无法启动 ${kindLabel(report.targetKind)} 构建验证`),
        textBlock("span", cancelled ? `${report.device} · 共生成 ${report.generatedFiles.length} 个文件；目标工程未经构建验证` : errorMessage(error)),
        textBlock("code", report.outputPath),
      );
      appendLog(`${cancelled ? "CANCEL" : "ERROR "} 转换完成，${cancelled ? "已取消" : "无法启动"} ${kindLabel(report.targetKind)} 构建验证${cancelled ? "" : ` · ${errorMessage(error)}`}`);
      markStep("output", cancelled ? "cancelled" : "error");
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
    appendLog(`${validation.success ? "DONE " : "ERROR"}  ${validation.summary}`);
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
  inspectionView.className = "inspection";
  const details = document.createElement("div");
  details.className = "summary-grid";
  details.append(
    metric("工程名称", result.name),
    metric("目标芯片", result.device),
    metric("转换方向", `${kindLabel(result.kind)} → ${kindLabel(result.targetKind)}`),
    metric("工程文件", String(result.files.length)),
  );
  // 被排除的文件会照常复制过去，但在目标工程里同样不参与构建。数量单独标出来，
  // 否则用户只看到「工程文件 12」，不知道其中有几个是不编译的。
  const excluded = result.files.filter((file) => file.excluded).length;
  if (excluded) details.append(metric("不参与构建", String(excluded)));
  const preview = result.files
    .slice(0, 6)
    .map((file) => (file.excluded ? `${file.path}（不参与构建）` : file.path))
    .join("  ·  ");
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
  // 实时日志区有 MAX_LOG_LINES 封顶，但同一份数据走报告这条路时原先零保护：
  // 一次 CCS 全量构建能有几万行，展开时 Chromium 要一次性做完 pre-wrap 布局，
  // 主线程冻结数秒。这里同样截断，完整内容让用户去开 logPath 指向的文件。
  const lines = report.log.trimEnd().split(/\r?\n/);
  if (lines.length > REPORT_LOG_LINES) {
    const dropped = lines.length - REPORT_LOG_LINES;
    log.textContent = `… 已省略较早的 ${dropped} 行${
      report.logPath ? "，完整日志见上方路径" : ""
    } …\n${lines.slice(dropped).join("\n")}`;
  } else {
    log.textContent = report.log;
  }
  details.append(summary, log);
  result.append(details);
  container.append(result);
}

async function runBuildValidation(
  projectPath: string,
  projectKind: ProjectKind,
  ccsInPlace: boolean,
): Promise<BuildValidationReport> {
  const operationId = crypto.randomUUID();
  logOperation = operationId;
  runningBuild = operationId;
  appendLog("BUILD  启动真实工具链构建验证");
  appendToLog("\n");
  cancelBuildButton.hidden = false;
  cancelBuildButton.disabled = false;
  try {
    return await invoke<BuildValidationReport>("validate_project_build", {
      projectPath,
      projectKind,
      ccsPath: ccsInput.value,
      keilPath: keilInput.value,
      ccsInPlace,
      searchDepth: Number(toolSearchDepth.value),
      operationId,
    });
  } finally {
    runningBuild = "";
    cancelBuildButton.hidden = true;
  }
}

/// 取消是「翻一个后端的标志位」，构建线程在下一次轮询时读到它，杀掉子进程后
/// 让整条调用链带着 BUILD_CANCELLED 退出——所以这里不等待，也不做别的收尾，
/// 正常的失败路径会把剩下的事做完。
function cancelRunningBuild(): void {
  if (!runningBuild) return;
  cancelBuildButton.disabled = true;
  appendLog("CANCEL 已请求取消，正在结束构建进程…");
  void invoke("cancel_build", { operationId: runningBuild }).catch((error: unknown) => {
    console.warn("取消构建失败", error);
  });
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

function markStep(
  name: "resource" | "project" | "output",
  // cancelled 单独一档：取消既不是成功也不是失败，用绿色渲染会和「构建验证通过」
  // 在视觉上完全一致，而这个工具的卖点正是真实构建验证——颜色和事实反着来最要命。
  state: "idle" | "ready" | "error" | "complete" | "cancelled",
): void {
  element(`${name}-step`).dataset.state = state;
  element(`${name}-progress`).dataset.state = state;
}

function setBusy(busy: boolean, title?: string, detail?: string): void {
  document.body.classList.toggle("is-busy", busy);
  terminalState.textContent = busy ? "运行中" : "就绪";
  // 原先只禁按钮，输入框和下拉框在后台任务跑着的时候仍然可编辑——而改动它们会触发
  // change 处理器，处理器里又是一对 setBusy(true)/setBusy(false)，于是后台任务还没结束，
  // 界面已经自己解除忙碌、把所有按钮放开了。取消按钮是唯一的例外，见 cancelRunningBuild。
  document.querySelectorAll<HTMLButtonElement | HTMLInputElement | HTMLSelectElement>(
    "button, input, select",
  ).forEach((control) => {
    // 取消按钮和「回到最新」都必须在构建期间保持可用：一个是唯一的止损出口，
    // 另一个是翻完历史日志后回到实时输出的唯一办法。
    if (control === cancelBuildButton || control === logFollowButton) return;
    control.disabled = busy;
  });
  if (title) {
    showCurrentStatus(title, detail ?? "");
  }
  if (!busy) updateActionState();
}

function updateActionState(): void {
  detectEnvironmentButton.disabled = appMode === "convert" && !inspection;
  // setBusy 收尾时会把所有控件一律放开，所以「只有 CCS 工程才能选验证方式」这类
  // 常驻规则必须写在这里重新加回去，不能只在渲染工程信息时设一次。
  ccsBuildMode.disabled = inspection?.kind !== "ccs";
  validateSourceButton.disabled = !sourceToolAvailable();
  validateSourceButton.title = inspection && !sourceToolAvailable()
    ? `未配置 ${kindLabel(inspection.kind)}，无法执行源工程构建验证`
    : "";
  configureSysconfigButton.disabled = appMode !== "setup" || !keilSetupReady();
  configureSysconfigButton.title = configureSysconfigButton.disabled
    ? "需要 SDK、Keil 与 SysConfig 路径"
    : "备份并更新 SDK 配置文件和 Keil Tools 菜单";
  const state = conversionState();
  convertButton.disabled = missingRequirements(state).length > 0;
  convertCaption.textContent = conversionCaption(state);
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
  appendLog(`${error ? "ERROR" : "INFO "}  ${title}${detail ? ` · ${detail}` : ""}`);
}

function showSetupStatus(title: string, detail = "", error = false): void {
  setupStatusView.className = error ? "status error" : "status muted";
  setupStatusView.replaceChildren(textBlock("strong", title), textBlock("span", detail));
  appendLog(`${error ? "ERROR" : "INFO "}  ${title}${detail ? ` · ${detail}` : ""}`);
}

function showCurrentStatus(title: string, detail = "", error = false): void {
  if (appMode === "setup") showSetupStatus(title, detail, error);
  else showStatus(title, detail, error);
}

// 一次 CCS 全量构建能吐出好几 MB 日志。原先每来一个 chunk 就 `textContent +=` 一次：
// 那是「把整段读出来、拼一遍、再整段写回去」，随日志变长退化成 O(n²)，
// 到后半程界面会明显卡顿，而且没有上限，长构建能把内存吃到几百 MB。
//
// 现在改成三件事：追加文本节点（不重写已有内容）、按帧合并写入、按行数封顶。
// 完整日志始终由后端在 report.log 里带回来，实时窗口裁掉早期内容不会丢信息。
const MAX_LOG_LINES = 6000;
const KEEP_LOG_LINES = 4000;
/// 构建报告里「查看完整构建日志」展开时最多渲染多少行。比实时区更严：
/// 这块是一次性铺开的，而实时区是增量追加。
const REPORT_LOG_LINES = 2000;

let logBuffer = "";
let logFlush = 0;
let logLines = 1; // #terminal-log 初始那行 "READY  等待操作"
let logEmpty = false;

function appendToLog(chunk: string): void {
  if (!chunk) return;
  logBuffer += chunk;
  // 构建高峰期一秒能来上百个 chunk，逐个写 DOM 会让渲染线程一直在重排。
  if (logFlush) return;
  logFlush = requestAnimationFrame(flushLog);
}

function flushLog(): void {
  logFlush = 0;
  if (!logBuffer) return;
  const pending = logBuffer;
  logBuffer = "";
  // 追加之前先记住用户是不是正贴着底部看。原先这里无条件滚到底，而构建期间每帧都会
  // 刷一次：滚轮刚往上滚，≤16ms 后就被拽回底部，PageUp 同理，等于翻不了历史日志。
  // 而看构建日志恰恰是这个工具的核心场景。留 32px 容差，避免因为分数像素判错。
  const stickToBottom = isLogScrolledToBottom();
  terminalLog.append(pending);
  logEmpty = false;
  for (const character of pending) if (character === "\n") logLines += 1;
  // 裁到比上限低一截而不是刚好到上限，否则之后每写一行都要重排一次整段文本。
  if (logLines > MAX_LOG_LINES) {
    const lines = (terminalLog.textContent ?? "").split("\n");
    const dropped = Math.max(0, lines.length - KEEP_LOG_LINES);
    terminalLog.textContent = `… 已省略较早的 ${dropped} 行，完整日志见构建报告 …\n${lines.slice(dropped).join("\n")}`;
    logLines = lines.length - dropped + 1;
  }
  if (stickToBottom) scrollLogToBottom();
  updateLogFollowState();
}

/// 距底部 32px 以内就算「贴着底部」。构建时日志一直在长，要求严格相等永远不成立。
function isLogScrolledToBottom(): boolean {
  return terminalLog.scrollHeight - terminalLog.scrollTop - terminalLog.clientHeight < 32;
}

function scrollLogToBottom(): void {
  terminalLog.scrollTop = terminalLog.scrollHeight;
}

/// 用户往上翻之后，得有个显眼的回去的办法——否则日志还在涨，手动滚到底很难。
function updateLogFollowState(): void {
  logFollowButton.hidden = isLogScrolledToBottom();
}

function clearLog(): void {
  cancelAnimationFrame(logFlush);
  logFlush = 0;
  logBuffer = "";
  logLines = 0;
  logEmpty = true;
  terminalLog.textContent = "";
  updateLogFollowState();
}

function appendLog(message: string): void {
  const timestamp = new Date().toLocaleTimeString("zh-CN", { hour12: false });
  appendToLog(`${logEmpty && !logBuffer ? "" : "\n"}[${timestamp}] ${message}`);
}

function setting(key: string, fallback = ""): string {
  return localStorage.getItem(`ti-toolbox.${key}`) ?? fallback;
}

function saveSetting(key: string, value: string): void {
  localStorage.setItem(`ti-toolbox.${key}`, value);
}

