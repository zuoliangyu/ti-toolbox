# 参与开发

感谢你愿意为 TI工具箱 出力。这份文档说明本地怎么把环境跑起来、提交前要过哪些检查，以及需要真实工具链的那部分测试怎么运行。

工程结构和几条改代码时必须守住的约束，见 [docs/architecture.md](docs/architecture.md)。

## 准备环境

这是一个 Windows-only 的 Tauri 2 应用，只在 Windows 上开发和构建。需要：

- Node.js 20 或更高
- Rust stable（含 `rustfmt`、`clippy` 组件）
- [Tauri 2 的 Windows 开发环境](https://v2.tauri.app/start/prerequisites/)（Visual Studio C++ 生成工具、WebView2 Runtime）

想验证转换结果还需要 MSPM0 SDK、MSPM0 CMSIS Pack，以及 CCS 和/或 Keil MDK——具体版本要求见 README 的「环境要求」。只改前端或只改纯逻辑的话，这些不装也能跑起来。

## 日常开发

```powershell
# 开发模式（首次会自动装 npm 依赖）
.\dev.ps1

# 打 Windows 安装包
.\build.ps1
```

## 提交前的检查

CI 会跑下面这几条，本地先过一遍能省一轮往返：

```powershell
# 前端：构建（含类型检查）与单元测试
npm run build
npm test

# Rust：格式、lint、测试
cd src-tauri
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

前端跑的是 `npm run build` 而不是只跑 `npx tsc --noEmit`：tsc 不看 `index.html` 入口、
也不做资源解析，改坏 vite 配置或入口脚本路径时它照样绿。

前端测试覆盖的是 `src/rules.ts` 里的准入规则——「CCS → Keil 必须先过严格构建验证」
这类是业务规则不是 UI 建议，后端 `convert_project` 也会独立复核一遍。规则单独抽一个
文件是因为 `main.ts` 在 import 时就会执行 `app.innerHTML = ...`，在 Node 里 import
必然抛错，规则留在那个文件里就一行都测不到。

`clippy` 那条是 `-D warnings`，警告等同报错。工具链跟着 stable 走，新版 rustc 引入新 lint 时这一步可能突然变红——那是提示去修（或就地 `#[allow]` 并写清楚原因），不是放宽门禁。

改版本号时四个地方要一起改，CI 有一个专门的 job 拦这件事：

- `src-tauri/Cargo.toml` 的 `[workspace.package]`
- `src-tauri/Cargo.lock`（跑一次 `cargo check` 就会同步）
- `src-tauri/tauri.conf.json`
- `package.json`

## 端到端测试

`converter-core` 里有几个测试要拿真实的 MSPM0 SDK（约 2 GB）、DFP pack 和样例工程去跑完整转换。这些东西体积太大不适合入库，所以相关测试标了 `#[ignore]`，路径改由环境变量提供。CI 不跑它们。

要在本地跑，先设好这几个环境变量：

| 变量 | 指向 |
| --- | --- |
| `TI_TOOLBOX_TEST_SDK` | MSPM0 SDK 根目录，例如 `C:\ti\mspm0_sdk_2_10_00_04` |
| `TI_TOOLBOX_TEST_PACK` | MSPM0 DFP pack 目录，例如 `D:\Keil_v5\ARM\Packs\TexasInstruments\MSPM0G1X0X_G3X0X_DFP\1.3.1` |
| `TI_TOOLBOX_TEST_CCS_PROJECT` | 一个可用的 CCS 样例工程目录（含 `.cproject`） |
| `TI_TOOLBOX_TEST_KEIL_PROJECT` | 含 `.uvprojx` 的那一层目录，**不是**它的上级 |

> `TI_TOOLBOX_TEST_KEIL_PROJECT` 这条容易踩坑：SDK 自带的样例长这样——
>
> ```
> empty/
> ├── empty.c          # 源文件在工程根
> ├── ticlang/         # CCS 工程
> └── keil/            # ← 要指到这一层
>     └── empty_LP_MSPM0G3507_nortos_keil.uvprojx
> ```
>
> 这里仍要指到 `keil/`：自动化测试不会传入界面上的手动方向，指到 `empty/` 时会因同时存在 CCS 和 Keil 工程而拒绝猜测。GUI 中可以先选“Keil → CCS”，再直接选择 `empty/`。

然后：

```powershell
$env:TI_TOOLBOX_TEST_SDK = "C:\ti\mspm0_sdk_2_10_00_04"
$env:TI_TOOLBOX_TEST_PACK = "D:\Keil_v5\ARM\Packs\TexasInstruments\MSPM0G1X0X_G3X0X_DFP\1.3.1"
$env:TI_TOOLBOX_TEST_CCS_PROJECT = "D:\projects\empty_MSPM0G3507_nortos_ticlang"
$env:TI_TOOLBOX_TEST_KEIL_PROJECT = "D:\projects\empty_LP_MSPM0G3507_nortos\keil"

cd src-tauri
cargo test -p ti-toolbox-core --lib --locked -- --ignored
```

少设一个变量，测试会直接 panic 并告诉你缺哪个，不会静默跳过。

CCS → Keil 的用例需要工程里已经有 `ti_msp_dl_config.c` / `.h`（也就是先在 CCS 里构建过一次），否则转换会按预期停下来报缺生成文件。

### 四个 SDK 样例的真实构建回归

在 `src-tauri` 下运行。沿用上面的 `TI_TOOLBOX_TEST_SDK` 和 `TI_TOOLBOX_TEST_PACK`，无需指定两个样例工程变量。测试会启动本机 CCS 和 Keil，默认跳过。每次用新的输出目录，串行运行以免多个 UV4 进程争用构建资源。

```powershell
$env:TI_TOOLBOX_TEST_CCS = "D:\ti\ccs2100\ccs"
$env:TI_TOOLBOX_TEST_KEIL = "D:\Keil_v5"
$env:TI_TOOLBOX_TEST_SYSCONFIG = "D:\ti\ccs2100\ccs\utils\sysconfig_1.28.0"
$env:TI_TOOLBOX_TEST_OUTPUT = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP ("ti4-" + [guid]::NewGuid().ToString("N").Substring(0,6)))).FullName
cargo test -p ti-toolbox-core --locked --test sdk_regression -- --ignored --test-threads=1
```

测试复制 LP_MSPM0G3507 的 SPI 连续 DMA 中断、CAN 转 I²C 桥接、高增益 ADC、IQMath MathACL 四个样例。每个样例先严格验证 CCS 工程，再转换并构建 Keil 目标。反向从 SDK 的 Keil 工程副本转换，严格验证生成的 CCS 目标。输出目录保留构建日志、转换工程和 CCS 的 `.out` 文件，方便核对。测试不烧录开发板。

## 提代码

- 从 `main` 开分支，按主题分批提交——一个提交只讲一件事，别把重构和行为修改混在一起。
- 提交信息用中文，第一行说清楚改了什么，正文说清楚**为什么**：这个仓库里的注释和提交信息都以「解释原因」为主，写「把 X 改成了 Y」的信息价值不大，写「原先 X 会在某某情况下出错」才有用。
- 注释同理。代码本身说得清的事不用注释；注释留给「为什么是这样」和「改动它会踩到什么」。
- 改了跨语言约定（比如取消消息、IPC 参数名）时，两侧一起改，并在提交信息里点名。见 [docs/architecture.md](docs/architecture.md) 的「不变量」一节。
