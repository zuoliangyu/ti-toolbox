//! 目录遍历。
//!
//! 这些函数曾经在 lib.rs 里各写各的，junction 的判断还互不一致：六处只判
//! `file_type().is_dir()`，而 Windows 上 junction 的 file_type 既不是 file 也不是
//! dir，于是链接后面那半棵树被整个跳过。[`should_descend`] 让这个**判据**只有一份。
//!
//! 但「要不要跟随链接」是**调用点的策略**，不是判据的一部分——见 [`LinkPolicy`]。

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

/// 遇到 junction / 目录 symlink 时跟不跟进去。
///
/// 两种都有真实理由，所以必须由调用点显式选：
/// - [`LinkPolicy::Follow`]：搜索起点是用户指定的安装目录或工程目录，链接后面确实
///   可能藏着要找的东西（工具本体、共享驱动源码）。
/// - [`LinkPolicy::RealDirsOnly`]：搜索目标一定是真目录，跟链接只会白走一大片。
///   典型是找 CCS 构建产物：工程里常有指向 SDK 的链接，跟下去等于顺手把半个
///   `C:\ti` 遍历一遍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkPolicy {
    Follow,
    RealDirsOnly,
}

/// 这个目录项该不该往下递归。
///
/// **不要**直接用 `entry.file_type().is_dir()`：Windows 上 junction 和目录 symlink 的
/// file_type 既不是 file 也不是 dir，那样判会把「装在链接后面的那半棵树」整个漏掉。
/// 本机实测：一个指向真实目录的 junction，`file_type().is_dir()` 是 false、
/// `path.is_dir()` 是 true、`is_symlink()` 是 true。
///
/// 嵌入式工程里用 junction 把共享驱动源码挂进工程树是常见做法，漏掉它们会让转换
/// 悄悄少一批 .c，转出的工程链接报未定义符号，而转换本身报「成功」。
///
/// `Follow` 下链接才额外 stat 一次目标，普通目录仍然只用枚举时就拿到的 file_type，
/// 不多付 syscall；`RealDirsOnly` 一次都不多付。
pub(crate) fn should_descend(
    entry: &fs::DirEntry,
    file_type: &fs::FileType,
    policy: LinkPolicy,
) -> bool {
    match policy {
        LinkPolicy::Follow => {
            file_type.is_dir() || (file_type.is_symlink() && entry.path().is_dir())
        }
        LinkPolicy::RealDirsOnly => file_type.is_dir(),
    }
}

pub(crate) fn find_tool_bounded(
    root: &Path,
    file_names: &[&str],
    depth: u8,
) -> Result<Option<PathBuf>, String> {
    let mut visited = HashSet::new();
    let mut directories = vec![root.to_path_buf()];
    for level in 0..=depth {
        directories.sort();
        let mut next = Vec::new();
        for directory in directories {
            // 跟随链接就必须防打转：两个互指的 junction 会让下面这轮无限展开。
            // 按 canonicalize 后的真实路径去重，顺带避免同一个目录被多条链接重复遍历。
            // canonicalize 失败就退回原路径，至少还能挡住字面重复。
            let identity = directory
                .canonicalize()
                .unwrap_or_else(|_| directory.clone());
            if !visited.insert(identity) {
                continue;
            }
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if directory == root => {
                    return Err(format!("无法搜索工具目录 {}：{error}", directory.display()));
                }
                Err(_) => continue,
            };
            let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_file()
                    && entry.file_name().to_str().is_some_and(|value| {
                        file_names
                            .iter()
                            .any(|name| value.eq_ignore_ascii_case(name))
                    })
                {
                    return Ok(Some(entry.path()));
                }
                if level < depth && should_descend(&entry, &file_type, LinkPolicy::Follow) {
                    next.push(entry.path());
                }
            }
        }
        directories = next;
    }
    Ok(None)
}

/// 深度优先找第一个满足 `matches` 的文件。
///
/// [`find_named_file`] / [`find_project_file`] / [`find_first_file`] 曾经是这段循环的
/// 三份逐行拷贝，只差一个谓词和深度上限——判据统一之后骨架还留着三份，改一处漏两处。
///
/// 目录项按文件名排序后再处理：`read_dir` 的顺序取决于文件系统状态，不排序的话
/// 同一个工程目录在不同机器上可能选中不同的 `.uvprojx`，转换结果就不可复现了。
fn find_file(
    root: &Path,
    remaining_depth: usize,
    matches: &dyn Fn(&fs::DirEntry) -> bool,
) -> Result<Option<PathBuf>, String> {
    let mut entries = fs::read_dir(root)
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_file() && matches(&entry) {
            return Ok(Some(entry.path()));
        }
        if remaining_depth > 0 && should_descend(&entry, &file_type, LinkPolicy::Follow) {
            if let Some(path) = find_file(&entry.path(), remaining_depth - 1, matches)? {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

fn has_extension(entry: &fs::DirEntry, extension: &str) -> bool {
    entry
        .path()
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

pub(crate) fn find_named_file(
    root: &Path,
    name: &str,
    remaining_depth: usize,
) -> Result<Option<PathBuf>, String> {
    find_file(root, remaining_depth, &|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
    })
}

pub(crate) fn list_relative_files(root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    fn visit(root: &Path, current: &Path, files: &mut Vec<String>) -> Result<(), String> {
        for entry in fs::read_dir(current).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let file_type = entry.file_type().map_err(|error| error.to_string())?;
            // 列的是转换输出目录，里面不该有链接；但判据不该在这里再写一份裸 is_dir()。
            if should_descend(&entry, &file_type, LinkPolicy::Follow) {
                visit(root, &entry.path(), files)?;
            } else {
                files.push(
                    entry
                        .path()
                        .strip_prefix(root)
                        .unwrap_or(&entry.path())
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
        Ok(())
    }
    visit(root, root, &mut files)?;
    Ok(files)
}

/// 不限深度地找第一个该扩展名的文件。用在 SDK 模板目录这种层级已知有限的地方。
pub(crate) fn find_first_file(root: &Path, extension: &str) -> Result<Option<PathBuf>, String> {
    find_file(root, usize::MAX, &|entry| has_extension(entry, extension))
}

pub(crate) fn find_project_file(
    root: &Path,
    extension: &str,
    remaining_depth: usize,
) -> Result<Option<PathBuf>, String> {
    find_file(root, remaining_depth, &|entry| {
        has_extension(entry, extension)
    })
}
