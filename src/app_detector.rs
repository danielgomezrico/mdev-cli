use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::models::{NodePm, ProjectType, PyFw};

/// Maximum directory depth descended when recursively discovering projects
/// under a starting directory (e.g. a workspace folder holding many repos at
/// `~/projects/<group>/<repo>`).
const MAX_DISCOVERY_DEPTH: usize = 6;
/// Maximum bytes to scan when looking for the FastAPI substring in
/// requirement / project files. 64 KiB is plenty for `pyproject.toml`
/// and `requirements.txt` while bounding cost.
const SCAN_BYTES: usize = 64 * 1024;

pub struct AppDetector;

impl AppDetector {
    pub fn new() -> Self {
        Self
    }

    /// Recursively discover every project rooted at or below `start_dir`:
    /// records the first project root found on every branch and stops
    /// descending there. Bounded by [`MAX_DISCOVERY_DEPTH`]; skips
    /// dependency/build/VCS directories. Sorted by path. `on_visit` sees every
    /// directory walked, so callers can show progress on big trees.
    pub fn discover_projects_with(
        &self,
        start_dir: &Path,
        on_visit: &mut dyn FnMut(&Path),
    ) -> Vec<(ProjectType, PathBuf)> {
        let mut found: Vec<(ProjectType, PathBuf)> = Vec::new();
        discover_recursive(start_dir, 0, &mut found, true, on_visit);
        found.sort_by(|a, b| a.1.cmp(&b.1));
        found
    }
}

/// Directory names never descended into during recursive project discovery:
/// dependency/build/VCS dirs that never host a sibling project we care about
/// and only inflate the walk cost.
fn is_discovery_skip_dir(name: &str) -> bool {
    matches!(
        name,
        // Dependency / build output
        "node_modules"
            | "target"
            | "build"
            | "Pods"
            | ".dart_tool"
            | "DerivedData"
            | "vendor"
            | "__pycache__"
            | ".venv"
            | "venv"
            | "env"
            | ".tox"
            | ".next"
            | ".nuxt"
            | ".turbo"
            // macOS home-folder containers that never hold user repos
            | "Library"
            | "Applications"
            | "Movies"
            | "Music"
            | "Pictures"
            | "Public"
            | "Parallels"
            // Editor / package-manager internals
            | "Caches"
            | "store"
            // SDK / module caches living directly under $HOME
            | "fvm"
            | "go"
            | "pkg"
            | "mod"
    )
}

/// Flutter platform subdirectories are part of the parent app, not separate
/// projects — skip them when descending from a Flutter scan root.
fn is_flutter_platform_subdir(parent_pt: &ProjectType, child_name: &str) -> bool {
    matches!(parent_pt, ProjectType::Flutter)
        && matches!(
            child_name,
            "android" | "ios" | "web" | "linux" | "macos" | "windows"
        )
}

/// Folder-by-folder discovery from `start_dir`:
///   • **Scan root** (the directory the command was invoked in): classify
///     self, then always walk children first. Container dirs like `$HOME`
///     often carry stray `package.json` / `Gemfile` markers — if any child
///     project exists, the root is not recorded. Only when no child project
///     is found is the scan root kept (e.g. you `cd`'d into a single repo) —
///     unless it is a git repo root (Cargo workspace, plugin + `example/`):
///     then it is kept alongside its children.
///   • **Deeper levels**: classify self; on match record and stop (project
///     internals are not separate projects); on unknown recurse into children.
fn discover_recursive(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(ProjectType, PathBuf)>,
    is_scan_root: bool,
    on_visit: &mut dyn FnMut(&Path),
) {
    on_visit(dir);
    let pt = classify_dir(dir);
    let is_project = pt != ProjectType::Unknown;

    if is_scan_root {
        discover_children(dir, depth, out, &pt, true, on_visit);
        return;
    }

    if is_project {
        out.push((pt.clone(), dir.to_path_buf()));
        return;
    }

    discover_children(dir, depth, out, &ProjectType::Unknown, false, on_visit);
}

fn discover_children(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(ProjectType, PathBuf)>,
    parent_pt: &ProjectType,
    is_scan_root: bool,
    on_visit: &mut dyn FnMut(&Path),
) {
    if depth >= MAX_DISCOVERY_DEPTH {
        if is_scan_root && *parent_pt != ProjectType::Unknown {
            out.push((parent_pt.clone(), dir.to_path_buf()));
        }
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        if is_scan_root && *parent_pt != ProjectType::Unknown {
            out.push((parent_pt.clone(), dir.to_path_buf()));
        }
        return;
    };

    let mut child_found = false;
    for entry in entries.flatten() {
        // Never follow symlinks: they may lead to another volume or loop.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || is_discovery_skip_dir(name) {
            continue;
        }
        if is_scan_root && is_flutter_platform_subdir(parent_pt, name) {
            continue;
        }
        let before = out.len();
        discover_recursive(&path, depth + 1, out, false, on_visit);
        if out.len() > before {
            child_found = true;
        }
    }

    let repo_root = dir.join(".git").exists();
    if is_scan_root && (!child_found || repo_root) && *parent_pt != ProjectType::Unknown {
        out.push((parent_pt.clone(), dir.to_path_buf()));
    }
}

/// Classify a single directory by checking anchor files in the
/// documented precedence order. First match wins; falls back to
/// `ProjectType::Unknown`.
fn classify_dir(dir: &Path) -> ProjectType {
    // 1. Flutter
    if dir.join("pubspec.yaml").exists() {
        return ProjectType::Flutter;
    }
    // 2. Rails (Gemfile + config/application.rb)
    let has_gemfile = dir.join("Gemfile").exists();
    if has_gemfile && dir.join("config").join("application.rb").exists() {
        return ProjectType::Ruby { rails: true };
    }
    // 3. Django (manage.py + python project marker)
    if dir.join("manage.py").exists()
        && (dir.join("pyproject.toml").exists()
            || dir.join("requirements.txt").exists()
            || dir.join("Pipfile").exists())
    {
        return ProjectType::Python {
            framework: Some(PyFw::Django),
        };
    }
    // 4. Python FastAPI — substring scan of pyproject.toml /
    //    requirements.txt (first 64 KiB, case-insensitive).
    let pyproject = dir.join("pyproject.toml");
    let requirements = dir.join("requirements.txt");
    let pyproject_exists = pyproject.exists();
    let requirements_exists = requirements.exists();
    if (pyproject_exists && file_head_contains_ci(&pyproject, "fastapi"))
        || (requirements_exists && file_head_contains_ci(&requirements, "fastapi"))
    {
        return ProjectType::Python {
            framework: Some(PyFw::FastAPI),
        };
    }
    // 5. Python (generic)
    if pyproject_exists
        || requirements_exists
        || dir.join("Pipfile").exists()
        || dir.join("uv.lock").exists()
        || dir.join("poetry.lock").exists()
    {
        return ProjectType::Python {
            framework: Some(PyFw::Generic),
        };
    }
    // 6. Node
    if dir.join("package.json").exists() {
        let manager = if dir.join("pnpm-lock.yaml").exists() {
            NodePm::Pnpm
        } else if dir.join("yarn.lock").exists() {
            NodePm::Yarn
        } else if dir.join("bun.lockb").exists() {
            NodePm::Bun
        } else {
            NodePm::Npm
        };
        return ProjectType::Node { manager };
    }
    // 7. Rust
    if dir.join("Cargo.toml").exists() {
        return ProjectType::Rust;
    }
    // 8. Go
    if dir.join("go.mod").exists() {
        return ProjectType::Go;
    }
    // 9. Android (app/build.gradle{,.kts}) — a strong native anchor must beat
    //    the bare-Gemfile Ruby fallback below, since native projects commonly
    //    carry a fastlane Gemfile at their root.
    if dir.join("app").join("build.gradle.kts").exists()
        || dir.join("app").join("build.gradle").exists()
    {
        return ProjectType::Android;
    }
    // 10. iOS (*.xcodeproj direct child)
    if dir_has_xcodeproj(dir) {
        return ProjectType::Ios;
    }
    // 11. Ruby (non-Rails) — Gemfile only (weak signal; checked last)
    if has_gemfile {
        return ProjectType::Ruby { rails: false };
    }
    ProjectType::Unknown
}

/// True if `dir` directly contains a `*.xcodeproj` directory.
fn dir_has_xcodeproj(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(ext) = path.extension() {
                if ext == "xcodeproj" {
                    return true;
                }
            }
        }
    }
    false
}

/// Read the first `SCAN_BYTES` of `path` (lossy UTF-8) and return
/// true iff `needle` (already lowercase) is found case-insensitively.
/// Returns false on any I/O error.
fn file_head_contains_ci(path: &Path, needle: &str) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; SCAN_BYTES];
    let n = match file.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let text = String::from_utf8_lossy(&buf[..n]);
    text.to_lowercase().contains(needle)
}

impl Default for AppDetector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use tempfile::TempDir;

    /// Marker descriptor: relative path + optional file contents. A trailing
    /// `/` in `path` means "create as directory"; everything else is a file.
    struct Marker {
        path: &'static str,
        contents: &'static str,
    }

    impl Marker {
        const fn file(path: &'static str) -> Self {
            Self { path, contents: "" }
        }
        const fn file_with(path: &'static str, contents: &'static str) -> Self {
            Self { path, contents }
        }
        const fn dir(path: &'static str) -> Self {
            // `path` must end with '/'.
            Self { path, contents: "" }
        }
    }

    fn seed(tmp: &TempDir, markers: &[Marker]) {
        for m in markers {
            let p = tmp.path().join(m.path.trim_end_matches('/'));
            if m.path.ends_with('/') {
                fs::create_dir_all(&p).unwrap();
            } else {
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(&p, m.contents).unwrap();
            }
        }
    }

    fn case(markers: &[Marker], expected: ProjectType) {
        let tmp = TempDir::new().unwrap();
        seed(&tmp, markers);
        let got = classify_dir(tmp.path());
        assert_eq!(
            got,
            expected,
            "classify_dir mismatch for markers {:?}",
            markers.iter().map(|m| m.path).collect::<Vec<_>>()
        );
    }

    #[test]
    fn flutter_pubspec() {
        case(&[Marker::file("pubspec.yaml")], ProjectType::Flutter);
    }

    #[test]
    fn android_app_build_gradle_kts() {
        case(
            &[Marker::file("app/build.gradle.kts")],
            ProjectType::Android,
        );
    }

    #[test]
    fn ios_xcodeproj_dir() {
        case(&[Marker::dir("Foo.xcodeproj/")], ProjectType::Ios);
    }

    #[test]
    fn node_pnpm() {
        case(
            &[Marker::file("package.json"), Marker::file("pnpm-lock.yaml")],
            ProjectType::Node {
                manager: NodePm::Pnpm,
            },
        );
    }

    #[test]
    fn node_yarn() {
        case(
            &[Marker::file("package.json"), Marker::file("yarn.lock")],
            ProjectType::Node {
                manager: NodePm::Yarn,
            },
        );
    }

    #[test]
    fn node_bun() {
        case(
            &[Marker::file("package.json"), Marker::file("bun.lockb")],
            ProjectType::Node {
                manager: NodePm::Bun,
            },
        );
    }

    #[test]
    fn node_npm_with_lock() {
        case(
            &[
                Marker::file("package.json"),
                Marker::file("package-lock.json"),
            ],
            ProjectType::Node {
                manager: NodePm::Npm,
            },
        );
    }

    #[test]
    fn node_npm_alone() {
        case(
            &[Marker::file("package.json")],
            ProjectType::Node {
                manager: NodePm::Npm,
            },
        );
    }

    #[test]
    fn rust_cargo_toml() {
        case(&[Marker::file("Cargo.toml")], ProjectType::Rust);
    }

    #[test]
    fn go_mod() {
        case(&[Marker::file("go.mod")], ProjectType::Go);
    }

    #[test]
    fn ruby_gemfile_only() {
        case(
            &[Marker::file("Gemfile")],
            ProjectType::Ruby { rails: false },
        );
    }

    #[test]
    fn ruby_rails() {
        case(
            &[
                Marker::file("Gemfile"),
                Marker::file("config/application.rb"),
            ],
            ProjectType::Ruby { rails: true },
        );
    }

    #[test]
    fn python_pyproject_generic() {
        case(
            &[Marker::file_with(
                "pyproject.toml",
                "[project]\nname = \"x\"\n",
            )],
            ProjectType::Python {
                framework: Some(PyFw::Generic),
            },
        );
    }

    #[test]
    fn python_pyproject_fastapi() {
        case(
            &[Marker::file_with(
                "pyproject.toml",
                "[project]\nname = \"x\"\ndependencies = [\"fastapi\"]\n",
            )],
            ProjectType::Python {
                framework: Some(PyFw::FastAPI),
            },
        );
    }

    #[test]
    fn python_django() {
        case(
            &[
                Marker::file("manage.py"),
                Marker::file_with("pyproject.toml", "[project]\nname = \"x\"\n"),
            ],
            ProjectType::Python {
                framework: Some(PyFw::Django),
            },
        );
    }

    #[test]
    fn empty_dir_is_unknown() {
        case(&[], ProjectType::Unknown);
    }

    // A fastlane Gemfile at an Android project root must not shadow the Android
    // anchor (regression: ha-android was misclassified as Ruby).
    #[test]
    fn android_with_fastlane_gemfile() {
        case(
            &[
                Marker::file("Gemfile"),
                Marker::file("app/build.gradle.kts"),
            ],
            ProjectType::Android,
        );
    }

    // Same precedence rule for an iOS project carrying a fastlane Gemfile.
    #[test]
    fn ios_with_fastlane_gemfile() {
        case(
            &[Marker::file("Gemfile"), Marker::dir("Foo.xcodeproj/")],
            ProjectType::Ios,
        );
    }

    fn roots(projects: &[(ProjectType, PathBuf)], base: &Path) -> Vec<String> {
        projects
            .iter()
            .map(|(_, p)| {
                p.strip_prefix(base)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    /// Pre-fix `discover_recursive`: classified the scan root and returned
    /// immediately without walking children — the source of the `$HOME` bug.
    fn legacy_discover_recursive(dir: &Path, depth: usize, out: &mut Vec<(ProjectType, PathBuf)>) {
        let pt = classify_dir(dir);
        if pt != ProjectType::Unknown {
            out.push((pt.clone(), dir.to_path_buf()));
            return;
        }
        if depth >= MAX_DISCOVERY_DEPTH {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || is_discovery_skip_dir(name) {
                continue;
            }
            legacy_discover_recursive(&path, depth + 1, out);
        }
    }

    fn legacy_discover_projects(start_dir: &Path) -> Vec<(ProjectType, PathBuf)> {
        let mut found: Vec<(ProjectType, PathBuf)> = Vec::new();
        legacy_discover_recursive(start_dir, 0, &mut found);
        found.sort_by(|a, b| a.1.cmp(&b.1));
        found
    }

    // Projects nested deeper than one level (the `~/projects/<group>/<repo>`
    // shape) must all be discovered, not just direct children.
    #[test]
    fn discover_finds_deeply_nested_projects() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("group-a/repo1/Cargo.toml"),
                Marker::file("group-a/repo2/go.mod"),
                Marker::file("group-b/nested/repo3/pubspec.yaml"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(
            roots(&got, tmp.path()),
            vec![
                "group-a/repo1".to_string(),
                "group-a/repo2".to_string(),
                "group-b/nested/repo3".to_string(),
            ]
        );
    }

    // A symlinked dir may point at another volume or form a cycle; purge
    // would then delete through it. Discovery must not follow it.
    #[cfg(unix)]
    #[test]
    fn discover_skips_symlinked_dirs() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        seed(&outside, &[Marker::file("ext/Cargo.toml")]);
        seed(&tmp, &[Marker::file("real/go.mod")]);
        std::os::unix::fs::symlink(outside.path().join("ext"), tmp.path().join("link")).unwrap();
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["real".to_string()]);
    }

    // Discovery stops at a project root: a Flutter app's internal android/ios
    // sub-projects must not surface as separate entries.
    #[test]
    fn discover_does_not_descend_into_found_project() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("app/pubspec.yaml"),
                Marker::file("app/android/app/build.gradle.kts"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["app".to_string()]);
        assert_eq!(got[0].0, ProjectType::Flutter);
    }

    /// Exact reproduction of the reported bug: `mdev purge` from `$HOME` with a
    /// stray `package.json` returned only `→ /Users/dan` and never reached
    /// `~/projects/...`. The fixed scanner must list nested repos and must not
    /// report the container root when children exist.
    #[test]
    fn regression_home_package_json_finds_nested_repos_not_container() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("package.json"),
                Marker::file("projects/open-source/cli-apps-helper/Cargo.toml"),
                Marker::file("projects/other-app/go.mod"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        let paths = roots(&got, tmp.path());
        assert_eq!(
            paths,
            vec![
                "projects/open-source/cli-apps-helper".to_string(),
                "projects/other-app".to_string(),
            ],
            "must discover nested repos under a container scan root"
        );
        assert!(
            !paths.contains(&"".to_string()),
            "container scan root must not be the only (or any) result when children exist"
        );
        assert_ne!(
            got.len(),
            1,
            "must not collapse to a single bogus project at the scan root"
        );
    }

    /// Documents the pre-fix failure mode: stopping at the first scan-root match.
    /// Kept so CI proves we understand the regression and won't reintroduce it.
    #[test]
    fn regression_legacy_scan_root_stop_would_miss_nested_repos() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("package.json"),
                Marker::file("projects/open-source/cli-apps-helper/Cargo.toml"),
                Marker::file("projects/other-app/go.mod"),
            ],
        );
        let legacy = legacy_discover_projects(tmp.path());
        let legacy_paths = roots(&legacy, tmp.path());
        assert_eq!(
            legacy_paths,
            vec!["".to_string()],
            "legacy behavior incorrectly reports only the container root"
        );

        let fixed = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        let fixed_paths = roots(&fixed, tmp.path());
        assert_ne!(
            fixed_paths, legacy_paths,
            "fixed discovery must differ from the legacy bug"
        );
        assert_eq!(fixed_paths.len(), 2);
    }

    // Container scan roots (e.g. $HOME) with stray marker files must not
    // block discovery of real projects nested underneath.
    #[test]
    fn discover_container_scan_root_defers_to_children_gemfile() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("Gemfile"),
                Marker::file("projects/open-source/cli-apps-helper/Cargo.toml"),
                Marker::file("projects/other-app/go.mod"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(
            roots(&got, tmp.path()),
            vec![
                "projects/open-source/cli-apps-helper".to_string(),
                "projects/other-app".to_string(),
            ]
        );
    }

    #[test]
    fn discover_container_scan_root_defers_to_children_package_json() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("package.json"),
                Marker::file("projects/foo/Cargo.toml"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["projects/foo".to_string()]);
    }

    // A repo-root project (Cargo workspace, Flutter plugin + example/) owns
    // the biggest artifacts: it is kept alongside its sub-projects.
    #[test]
    fn discover_repo_root_project_kept_with_children() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file(".git/HEAD"),
                Marker::file("Cargo.toml"),
                Marker::file("crates/core/Cargo.toml"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(
            roots(&got, tmp.path()),
            vec!["".to_string(), "crates/core".to_string()]
        );
    }

    // A standalone project at the scan root (no child projects) is still found.
    #[test]
    fn discover_scan_root_kept_when_no_children() {
        let tmp = TempDir::new().unwrap();
        seed(&tmp, &[Marker::file("Gemfile")]);
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["".to_string()]);
        assert_eq!(got[0].0, ProjectType::Ruby { rails: false });
    }

    // Strong project at scan root does not descend into its own internals.
    #[test]
    fn discover_strong_scan_root_does_not_descend() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("pubspec.yaml"),
                Marker::file("android/app/build.gradle.kts"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["".to_string()]);
        assert_eq!(got[0].0, ProjectType::Flutter);
    }

    #[test]
    fn discover_skips_macos_home_containers() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("package.json"),
                Marker::file("Library/Zed/pkg/package.json"),
                Marker::file("projects/real/Cargo.toml"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["projects/real".to_string()]);
    }

    // Dependency/build/VCS dirs are never descended into during discovery.
    #[test]
    fn discover_skips_dependency_dirs() {
        let tmp = TempDir::new().unwrap();
        seed(
            &tmp,
            &[
                Marker::file("node_modules/pkg/Cargo.toml"),
                Marker::file(".git/sub/go.mod"),
                Marker::file("real/Cargo.toml"),
            ],
        );
        let got = AppDetector::new().discover_projects_with(tmp.path(), &mut |_| {});
        assert_eq!(roots(&got, tmp.path()), vec!["real".to_string()]);
    }
}
