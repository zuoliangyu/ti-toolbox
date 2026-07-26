//! 与 Windows 打交道的那一层：拉子进程、读写注册表、按控制台代码页解码。
//!
//! 单独成一个模块，是为了让「这些是平台细节」在文件层面就看得出来——
//! 其余模块只该调这里的函数，不该自己去 Command::new("reg") 或猜编码。

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

/// `reg.exe` 把结果按系统/控制台代码页写出（中文 Windows 上是 CP936），从来不是 UTF-8。
/// 直接 `from_utf8_lossy` 会把所有非 ASCII 变成 U+FFFD，而注册表里存的恰恰是安装路径和
/// 「TI工具箱 SysConfig」这样的标题——一旦变成问号，本工具就认不出自己上次写进 Keil
/// Tools 菜单的槽位，用户每点一次一键配置就多占一格。
///
/// Tauri 应用是 GUI 子系统、根本没有控制台，`chcp 65001` 之类的办法用不上，
/// 所以这里直接按代码页解码。
#[cfg(windows)]
pub(crate) fn decode_console_bytes(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;

    // 重定向到管道时 Windows 控制台程序用的是 OEM 代码页；中文 Windows 上 OEM 与 ANSI
    // 都是 936，差异只在西文系统上体现（437/850 对 1252），那里又基本只有 ASCII。
    const CP_OEMCP: u32 = 1;

    if bytes.is_empty() {
        return String::new();
    }
    let length = bytes.len().min(i32::MAX as usize) as i32;
    let needed = unsafe {
        MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), length, std::ptr::null_mut(), 0)
    };
    if needed <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            length,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    wide.truncate(written as usize);
    String::from_utf16_lossy(&wide)
}

#[cfg(not(windows))]
pub(crate) fn decode_console_bytes(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// 建一个不会弹控制台窗口的 [`Command`]。
///
/// 发布版是 `windows_subsystem = "windows"`（没有控制台），拉起 reg.exe / gmake.exe /
/// UV4.exe 这类 CUI 程序时，即使 stdout 已经重定向到管道，Windows 仍会为它新分配一个
/// 控制台窗口——用户点一次「一键配置」会连闪好几个黑框并抢走焦点。
/// `CREATE_NO_WINDOW` 关掉这个行为。
pub fn console_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
    }
    command
}

/// 拼出 System32 下某个系统程序的绝对路径。
///
/// Rust 在 Windows 上对不含路径分隔符的程序名会先搜「当前 exe 所在目录」再搜 PATH，
/// 不是硬绑 System32。便携版常被解压到「下载」目录直接运行，同目录里放一个 reg.exe
/// 就能在用户点「自动检测」时被执行。取 `SystemRoot`，取不到再退回 `C:\Windows`。
pub fn system32(executable: &str) -> PathBuf {
    system32_under(
        std::env::var_os("SystemRoot").map(PathBuf::from),
        executable,
    )
}

/// [`system32`] 的纯函数形态，方便测「SystemRoot 缺失」这条分支——直接在测试里
/// 改进程级环境变量的话，`cargo test` 并行跑时会干扰同时调用 `system32()` 的其它测试。
pub(crate) fn system32_under(system_root: Option<PathBuf>, executable: &str) -> PathBuf {
    system_root
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join(executable)
}

/// System32 里的 `reg.exe`，不弹窗。所有注册表读写都必须走这里。
pub(crate) fn reg_command() -> Command {
    console_command(system32("reg.exe"))
}

/// 结束一个子进程**连同它派生的整棵进程树**。
///
/// `Child::kill` 在 Windows 上是 TerminateProcess，只结束目标进程本身。而这里拉起的
/// 都是「壳」：eclipsec 会派生 armcl.exe，gmake 会派生一串编译器进程。只杀壳的话，
/// 编译器还活着、还占着 `%TEMP%\ti-toolbox-ccs-validation-<id>` 里的文件，随后
/// `ScopedDir::drop` 的 remove_dir_all 会静默失败，残留要等 24 小时后才被清掉。
///
/// 用 `taskkill /T /F` 按 PID 连带子进程一起结束；它不可用或失败时退回 `Child::kill`，
/// 至少保证壳一定会死。两种路径之后都要 `wait` 一次回收句柄。
pub(crate) fn kill_process_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let killed = console_command(system32("taskkill.exe"))
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .output()
            .is_ok_and(|output| output.status.success());
        if killed {
            let _ = child.wait();
            return;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn version_key(value: &str) -> Vec<u32> {
    value
        .split(|character: char| !character.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse().ok())
        .collect()
}

pub(crate) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 转换时用的命令行入口。CCS 20/21 自带的 SysConfig 只提供这一个。
pub(crate) fn sysconfig_cli_executable(root: &Path) -> PathBuf {
    root.join("sysconfig_cli.bat")
}

pub(crate) fn query_registry_string(key: &str, value: &str) -> Option<String> {
    let output = reg_command()
        .args(["query", key, "/v", value])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    decode_console_bytes(&output.stdout)
        .lines()
        .find_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix(value)?.trim_start();
            rest.strip_prefix("REG_SZ")
                .map(|value| value.trim().to_string())
        })
}

pub(crate) fn query_registry_key(key: &str) -> Result<String, String> {
    let output = reg_command()
        .args(["query", key])
        .output()
        .map_err(|error| format!("无法读取 Keil Tools 配置：{error}"))?;
    // 键不存在时 reg.exe 以非零码退出，这里当成「没配过」而非错误，返回空串。
    if output.status.success() {
        Ok(decode_console_bytes(&output.stdout))
    } else {
        Ok(String::new())
    }
}

pub(crate) fn add_registry_value(
    key: &str,
    name: &str,
    kind: &str,
    value: &str,
) -> Result<(), String> {
    let output = reg_command()
        .args(["add", key, "/v", name, "/t", kind, "/d", value, "/f"])
        .output()
        .map_err(|error| format!("无法写入 Keil Tools 配置：{error}"))?;
    output
        .status
        .success()
        .then_some(())
        .ok_or_else(|| format!("写入 Keil Tools 配置项 {name} 失败"))
}

pub(crate) fn delete_registry_value(key: &str, name: &str) -> Result<(), String> {
    let output = reg_command()
        .args(["delete", key, "/v", name, "/f"])
        .output()
        .map_err(|error| format!("无法清理 Keil Tools 配置：{error}"))?;
    if output.status.success() {
        return Ok(());
    }
    // `reg delete` 删一个本来就不存在的值同样退出码 1（实测：值缺失、键缺失都是如此）。
    // 回滚时大部分值本来就没写成功，把这种情况当失败的话，一次干净的回滚会被报成
    // 「未能清理已写入的部分」，反过来吓用户去手动删一条并不存在的菜单项。
    //
    // 判据不能去匹配 reg.exe 的错误文案——它随系统语言变，猜错了就是静默的错误分支。
    // 直接查值还在不在，语言无关。
    if !registry_value_exists(key, name) {
        return Ok(());
    }
    Err(format!(
        "清理 Keil Tools 配置项 {name} 失败：{}",
        decode_console_bytes(&output.stderr).trim()
    ))
}

/// 查某个注册表值是否存在。查不动（reg.exe 起不来）时保守地当成「存在」，
/// 让调用方按失败处理，而不是把一次真正的清理失败当成功糊弄过去。
pub(crate) fn registry_value_exists(key: &str, name: &str) -> bool {
    reg_command()
        .args(["query", key, "/v", name])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(true)
}
