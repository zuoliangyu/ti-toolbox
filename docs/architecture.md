# 架构说明

这份文档写给要改这份代码的人，讲清楚三层分别管什么、一次转换在里面怎么流动，以及两条改动时必须守住的不变量。

## 三层

```
src/main.ts            前端：DOM、状态机、IPC 调用
      ↕ invoke / listen
src-tauri/src/lib.rs   IPC 层：命令注册、权限白名单、取消登记、事件转发
      ↕ 普通函数调用
src-tauri/converter-core/src/lib.rs   领域逻辑：解析、转换、构建验证、环境探测
```

- **`converter-core`** 是一个不依赖 Tauri 的普通 crate。它不知道有窗口、有事件、有前端——进度靠调用方传进来的闭包往外吐，取消靠调用方传进来的闭包往里问。所以它可以脱离 GUI 单独测试，仓库里的绝大部分测试都在这一层。
- **`src-tauri/src/lib.rs`** 只做胶水：把 `#[tauri::command]` 的参数转成领域类型，把领域层的进度回调转成 `build-log` 事件，把取消标志位存进 `BuildRegistry`。这里不该出现工程格式、路径推断之类的知识。
- **`src/main.ts`** 是纯 DOM，没有框架。整个界面就是一份模板字符串加一组事件处理器。

## 一次 CCS → Keil 转换

1. `inspect_project` —— 认出这是 CCS 还是 Keil 工程，读出芯片型号和文件清单。
2. `discover_environment` —— 找 SDK、Pack、CCS、Keil、SysConfig；用户也可以手填。
3. `validate_project_build` —— **严格构建验证**。先把工程复制到 `%TEMP%` 下的临时目录，用 CCS 的 `eclipsec.exe`（CCS 12）或 `ccs-serverc.exe`（CCS 20/21）导入并做一次 Clean + Full Build；通过之后，再用 `gmake` 带 `--unused_section_elimination=off` 重链一次。

   重链这一步是这个工具存在的理由之一：CCS 默认会把没人引用的 section 整段丢掉，于是工程里明明有未定义符号，普通编译也能过；而转换到 Keil 之后链接器行为不同，问题才暴露出来。保留未使用 section 重链一次，就能在转换之前把这类问题逼出来。**所以 CCS → Keil 必须先过严格验证才允许转换**，这是业务规则，不是 UI 上的建议。
4. `convert_project` 按目标 IDE 生成工程文件。请求的 `projectPath` 始终指向原工程，`validatedProjectPath` 可选，仅在使用已验证的 CCS 副本时传入副本路径。转换优先从副本读文件，创建输出目录之前会检查输出位置，禁止写入原工程或验证副本内部。
   生成 Keil 工程时，保留模板的 DriverLib，并读取与严格重链接相同的构建目录下的 `device.cmd.genlibs`。对于清单中的 `ti/…/lib/ticlang/…/*.a`，在所选 SDK 的 `source` 下按 `lib/keil` 查找相同变体，逐个引用并去重。清单缺失时沿用模板。
5. 再来一次 `validate_project_build`，这次验证生成出来的工程。

Keil → CCS 少一步：Keil 没有对应的「保留未使用 section」问题，源工程验证是可选的，用户确认风险后可以跳过。

## 不变量

改动下面两条时，两边必须一起改。它们跨越语言或跨越所有权边界，编译器帮不上忙。

### 一、取消消息是跨语言契约

`BUILD_CANCELLED`（`"构建已被用户取消"`）在两处各有一份字面量：

- `src-tauri/converter-core/src/lib.rs` 的 `pub const BUILD_CANCELLED`
- `src/main.ts` 的 `const BUILD_CANCELLED`

前端靠**错误信息与它逐字相等**来区分「用户主动点了取消」和「构建真的挂了」——前者显示成中性结果，后者标红。取消可能发生在调用链的任何一层，所以给错误加前缀的 `prefixed()` 特意放过这一条：套上一层「CCS 调用失败：」，前端就认不出来了，用户点完取消会看到一句莫名其妙的报错。

`converter-core` 里有一个测试专门盯着这件事（`keeps_the_cancellation_message_intact_through_the_layers`），但它只能守住 Rust 这一侧。改字面量时记得同步改 `main.ts`。

### 二、临时验证目录的所有权会转手

CCS 严格验证会在 `%TEMP%` 下创建 `tt-ccs-<16 位十六进制 ID>` 目录。CCS 在输出路径中重复使用工程名，因此元数据和工作区的子目录分别缩写为 `m` 和 `w`，给链接器留出路径长度。目录由 `ScopedDir` 持有，默认在 Drop 时删除。

只有一种情况例外：**严格验证通过，且工程是拷进临时目录跑的**。这时目录里躺着的是已验证的工程，转换要拿它当输入，于是 `ScopedDir::keep()` 放弃所有权，路径经 `cleanup_path` 交给前端。从这一刻起：

- 前端有责任最终调 `cleanup_validation_copy` 把它删掉。`src/main.ts` 的 `discardSourceValidation()` 是唯一的出口，每次新验证开始前、每次转换收尾时都要走它——`sourceCleanupPath` 一旦被新路径覆盖，旧目录就再没人认领了。
- `cleanup_validation_copy` 解析真实路径后只接受 `%TEMP%` 的直接子目录，目录名必须符合上述格式或旧版 `ti-toolbox-ccs-validation-<十进制 ID>`。过期清理使用同一命名规则。

清理命令在 `spawn_blocking` 中递归删除文件，前端等待清理完成，窗口主线程仍能处理消息。作为兜底，每次开始新的 CCS 验证前会扫一遍 `%TEMP%`，删掉一天以前的同前缀残留（上次运行被强杀时留下的）。阈值取一天是为了不误删正在用的目录。

## 其他值得知道的

- **Windows 专属**。这个 crate 调 `reg.exe`、按 Windows 路径语义处理盘符和 UNC，还有 `#[cfg(windows)]` 的测试。CI 的 Rust job 跑在 `windows-latest`，在 Linux 上跑等于放过一半断言。
- **`reg.exe` 的输出按 OEM 代码页解码**，不是 UTF-8 也不是 ANSI。中文 Windows 上走 `MultiByteToWideChar(CP_OEMCP)`，直接当 UTF-8 读会得到乱码路径。
- **外链白名单**。`open_external_link` 只放行硬编码的几个地址加上 `keil.arm.com/packs/` 前缀下的 URL，尾部还要过一遍字符校验。加新链接要同时改白名单和它的测试。
- **不要在 `converter-core` 里 `canonicalize()` 用户给的路径**再拿去拼错误信息：Windows 会返回 `\\?\` 前缀，直接显示给用户很难看。测试里比较路径时可以两边都 canonicalize。
