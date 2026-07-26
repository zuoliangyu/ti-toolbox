//! 目录遍历。
//!
//! 这些函数曾经在 lib.rs 里各写各的，junction 的处理还互不一致：六处只判
//! `file_type().is_dir()`，而 Windows 上 junction 的 file_type 既不是 file 也不是
//! dir，于是链接后面那半棵树被整个跳过。[`should_descend`] 就是为了让这个判据
//! 只有一份。

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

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
/// 链接才额外 stat 一次目标，普通目录仍然只用枚举时就拿到的 file_type，不多付 syscall。
pub(crate) fn should_descend(entry: &fs::DirEntry, file_type: &fs::FileType) -> bool {
    file_type.is_dir() || (file_type.is_symlink() && entry.path().is_dir())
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
                if level < depth && should_descend(&entry, &file_type) {
                    next.push(entry.path());
                }
            }
        }
        directories = next;
    }
    Ok(None)
}

pub(crate) fn find_named_file(
    root: &Path,
    name: &str,
    remaining_depth: usize,
) -> Result<Option<PathBuf>, String> {
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_file()
            && entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
        {
            return Ok(Some(entry.path()));
        }
        if remaining_depth > 0 && should_descend(&entry, &file_type) {
            if let Some(path) = find_named_file(&entry.path(), name, remaining_depth - 1)? {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

pub(crate) fn list_relative_files(root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    fn visit(root: &Path, current: &Path, files: &mut Vec<String>) -> Result<(), String> {
        for entry in fs::read_dir(current).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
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

pub(crate) fn find_first_file(root: &Path, extension: &str) -> Result<Option<PathBuf>, String> {
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if should_descend(&entry, &file_type) {
            if let Some(path) = find_first_file(&entry.path(), extension)? {
                return Ok(Some(path));
            }
        } else if entry
            .path()
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

pub(crate) fn find_project_file(
    root: &Path,
    extension: &str,
    remaining_depth: usize,
) -> Result<Option<PathBuf>, String> {
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_file()
            && entry
                .path()
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        {
            return Ok(Some(entry.path()));
        }
        if remaining_depth > 0 && should_descend(&entry, &file_type) {
            if let Some(path) = find_project_file(&entry.path(), extension, remaining_depth - 1)? {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}
