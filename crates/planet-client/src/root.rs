//! **Where a run's package is, resolved rather than inferred from the working directory.**
//!
//! The window used to read `generated/` relative to whatever directory it was started in, so a run
//! started anywhere else reported "no package in generated/" about a tree that had one. This module is
//! the fix, and it is a pure function so the resolution is provable without opening a window.
//!
//! The order is stated, and each step names what it used:
//!
//! 1. `--root`, when the caller gave one;
//! 2. `PLANET_ROOT`, when the environment carries one;
//! 3. the executable's own tree: the nearest ancestor named `target`, and that ancestor's parent;
//! 4. the working directory, as the last resort.
//!
//! A relative `--root` or `PLANET_ROOT` is resolved against the working directory, because that is the
//! only base a caller can mean by a relative path.

use std::path::{Path, PathBuf};

/// The root a run reads its packages from, with the working directory as the base for a relative
/// override.
pub fn resolve(
    explicit: Option<&Path>,
    env: Option<&Path>,
    exe: Option<&Path>,
    cwd: &Path,
) -> PathBuf {
    if let Some(path) = explicit {
        return absolute(path, cwd);
    }
    if let Some(path) = env {
        return absolute(path, cwd);
    }
    if let Some(exe) = exe {
        if let Some(root) = from_executable(exe) {
            return root;
        }
    }
    cwd.to_path_buf()
}

/// The executable's tree: `<root>/target/<profile>/<binary>` answers `<root>`.
fn from_executable(exe: &Path) -> Option<PathBuf> {
    let mut ancestor = exe.parent();
    while let Some(dir) = ancestor {
        if dir.file_name().and_then(|name| name.to_str()) == Some("target") {
            return dir.parent().map(Path::to_path_buf);
        }
        ancestor = dir.parent();
    }
    None
}

fn absolute(path: &Path, cwd: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cwd() -> PathBuf {
        PathBuf::from("C:/work/elsewhere")
    }

    fn exe() -> PathBuf {
        PathBuf::from("C:/tree/target/debug/window.exe")
    }

    #[test]
    fn an_explicit_root_wins_and_a_relative_one_is_resolved_against_the_cwd() {
        assert_eq!(
            resolve(Some(Path::new("C:/tree")), None, Some(&exe()), &cwd()),
            PathBuf::from("C:/tree")
        );
        assert_eq!(
            resolve(Some(Path::new("tree")), None, Some(&exe()), &cwd()),
            PathBuf::from("C:/work/elsewhere/tree")
        );
    }

    #[test]
    fn the_environment_root_is_used_when_the_caller_gave_none() {
        assert_eq!(
            resolve(None, Some(Path::new("C:/env")), Some(&exe()), &cwd()),
            PathBuf::from("C:/env")
        );
    }

    #[test]
    fn the_executables_tree_is_found_from_any_working_directory() {
        assert_eq!(
            resolve(None, None, Some(Path::new("C:/tree/target/debug/window.exe")), &cwd()),
            PathBuf::from("C:/tree")
        );
        assert_eq!(
            resolve(None, None, Some(Path::new("C:/tree/target/debug/deps/window.exe")), &cwd()),
            PathBuf::from("C:/tree")
        );
    }

    #[test]
    fn a_binary_outside_a_target_tree_falls_back_to_the_working_directory() {
        assert_eq!(
            resolve(None, None, Some(Path::new("C:/usr/bin/window")), &cwd()),
            cwd()
        );
        assert_eq!(resolve(None, None, None, &cwd()), cwd());
    }
}
