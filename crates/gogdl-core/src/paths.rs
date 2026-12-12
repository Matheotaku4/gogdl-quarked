//! Path validation. GOG paths come from a remote server, so every component is
//! treated as untrusted.

use crate::error::{Error, Result};
use std::path::{Component, Path, PathBuf};

/// Convert a depot path (`\` or `/`, optional leading slash) into a safe,
/// relative path below an install root.
pub fn safe_relative(input: &str) -> Result<PathBuf> {
    if input.contains('\0') {
        return Err(Error::UnsafePath(input.to_string()));
    }
    let normalized = input.replace('\\', "/");
    // Reject Windows drive paths even on Linux: a depot path must stay below
    // the install root.
    if normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
    {
        return Err(Error::UnsafePath(input.to_string()));
    }
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err(Error::UnsafePath(input.to_string()));
    }
    let mut output = PathBuf::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => {
                if part.is_empty() {
                    return Err(Error::UnsafePath(input.to_string()));
                }
                output.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::UnsafePath(input.to_string()));
            }
        }
    }
    if output.as_os_str().is_empty() {
        return Err(Error::UnsafePath(input.to_string()));
    }
    Ok(output)
}

/// Validate a folder name from build metadata. Nested folders are allowed.
pub fn safe_folder(input: &str) -> Result<String> {
    let input = input.trim();
    if input.is_empty() || input.starts_with(['/', '\\']) {
        return Err(Error::UnsafePath(input.to_string()));
    }
    let path = safe_relative(input)?;
    let mut parts = Vec::new();
    for component in path.components() {
        if let Component::Normal(part) = component {
            let text = part
                .to_str()
                .ok_or_else(|| Error::UnsafePath(input.to_string()))?;
            parts.push(text);
        }
    }
    if parts.is_empty() {
        return Err(Error::UnsafePath(input.to_string()));
    }
    Ok(parts.join("/"))
}

/// Validate a cloud save directory name: one non-empty component.
pub fn safe_save_dir(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(Error::UnsafePath(input.to_string()));
    }
    if trimmed.contains(['/', '\\', '\0']) {
        return Err(Error::UnsafePath(input.to_string()));
    }
    Ok(trimmed.to_string())
}

/// Join a validated relative path to a root.
pub fn join_inside(root: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.is_absolute() {
        return Err(Error::UnsafePath(relative.display().to_string()));
    }
    let mut output = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => output.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::UnsafePath(relative.display().to_string()));
            }
        }
    }
    Ok(output)
}

/// Validate a symlink target. It must be relative and stay relative to the
/// link's parent; depot links never point outside the install.
pub fn safe_link_target(input: &str) -> Result<PathBuf> {
    let normalized = input.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(Error::UnsafePath(input.to_string()));
    }
    safe_relative(&normalized)
}

/// Numeric GOG product id.
pub fn validate_product_id(product_id: &str) -> Result<&str> {
    let product_id = product_id.trim();
    if product_id.is_empty() || product_id.len() > 32 {
        return Err(Error::Invalid("missing GOG product id".to_string()));
    }
    if !product_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::Invalid(format!(
            "GOG product id must be numeric: {product_id}"
        )));
    }
    Ok(product_id)
}

/// Remove a file and then empty parent directories, never outside `root`.
pub fn remove_file_and_empty_parents(root: &Path, relative: &Path) {
    let Ok(path) = join_inside(root, relative) else {
        return;
    };
    let _ = std::fs::remove_file(&path);
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory == root || !directory.starts_with(root) {
            break;
        }
        if std::fs::remove_dir(directory).is_err() {
            break;
        }
        parent = directory.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depot_paths_are_normalized() {
        assert_eq!(
            safe_relative("\\\\Game\\\\bin\\game.exe").unwrap(),
            PathBuf::from("Game/bin/game.exe")
        );
        assert_eq!(
            safe_relative("/Game/file.txt").unwrap(),
            PathBuf::from("Game/file.txt")
        );
        assert_eq!(
            safe_relative("./Game/file.txt").unwrap(),
            PathBuf::from("Game/file.txt")
        );
    }

    #[test]
    fn escaping_paths_are_rejected() {
        for path in [
            "../etc/passwd",
            "Game/../../etc/passwd",
            "/etc/passwd/..",
            "C:\\Windows\\system32",
            "",
            "/",
            "Game/\0file",
        ] {
            assert!(safe_relative(path).is_err(), "{path} should be rejected");
        }
    }

    #[test]
    fn folder_names_can_be_nested_but_not_escape() {
        assert_eq!(safe_folder("Pack/Game").unwrap(), "Pack/Game");
        assert!(safe_folder("../Game").is_err());
        assert!(safe_folder("/Game").is_err());
        assert!(safe_folder("  ").is_err());
    }

    #[test]
    fn save_directory_is_one_component() {
        assert_eq!(safe_save_dir("__default").unwrap(), "__default");
        for value in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(safe_save_dir(value).is_err(), "{value} should be rejected");
        }
    }

    #[test]
    fn symlink_targets_cannot_be_absolute() {
        assert!(safe_link_target("../outside").is_err());
        assert!(safe_link_target("/etc/passwd").is_err());
        assert_eq!(
            safe_link_target("other/file").unwrap(),
            PathBuf::from("other/file")
        );
    }
}
