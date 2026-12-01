//! Xcode leftovers; simulators themselves are in `emulators`. Only yields
//! candidates when `~/Library/Developer` exists (macOS).

use std::path::Path;

use super::super::candidate::{display_path, Candidate, Category, Size, Target, Tier};
use super::{child_dirs, existing, process_running, tier_unless_busy, ScanContext, Scanner};

pub struct XcodeScanner;

/// How many newest DeviceSupport versions stay unchecked by default.
const KEEP_DEVICE_SUPPORT: usize = 2;
/// Processes that write DerivedData.
const XCODE_PROCESS: &str = "Xcode.app/Contents/MacOS/Xcode|xcodebuild";

impl Scanner for XcodeScanner {
    fn category(&self) -> Category {
        Category::Xcode
    }

    fn scan(&self, ctx: &ScanContext) -> Vec<Candidate> {
        let dev = ctx.home.join("Library").join("Developer");
        if !dev.is_dir() {
            return Vec::new();
        }
        let xcode = dev.join("Xcode");
        let mut out = Vec::new();
        let name_of = |p: &Path| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };

        let derived = child_dirs(&xcode.join("DerivedData"));
        if !derived.is_empty() {
            let tier = tier_unless_busy(process_running(ctx, XCODE_PROCESS));
            for p in derived {
                out.push(Candidate::new(
                    Category::Xcode,
                    "DerivedData",
                    name_of(&p),
                    Target::dir(p),
                    Size::Unknown,
                    tier,
                ));
            }
        }

        for p in child_dirs(&xcode.join("Archives")) {
            out.push(Candidate::new(
                Category::Xcode,
                "Archives",
                name_of(&p),
                Target::dir(p),
                Size::Unknown,
                Tier::Global,
            ));
        }

        for platform in ["iOS", "watchOS", "tvOS", "visionOS"] {
            let group = format!("{platform} DeviceSupport");
            let dir = xcode.join(&group);
            let dirs = child_dirs(&dir);
            let names: Vec<String> = dirs.iter().map(|p| name_of(p)).collect();
            let keep = newest_versions(&names, KEEP_DEVICE_SUPPORT);
            for (p, name) in dirs.into_iter().zip(names) {
                let tier = if keep.contains(&name) {
                    Tier::Global
                } else {
                    Tier::Local
                };
                out.push(Candidate::new(
                    Category::Xcode,
                    group.clone(),
                    name,
                    Target::dir(p),
                    Size::Unknown,
                    tier,
                ));
            }
        }

        let mut misc = vec![
            xcode.join("Products"),
            ctx.home
                .join("Library")
                .join("Caches")
                .join("com.apple.dt.Xcode"),
        ];
        misc.push(dev.join("CoreSimulator").join("Caches"));
        for p in existing(misc) {
            out.push(Candidate::new(
                Category::Xcode,
                "Xcode caches",
                display_path(&p, &ctx.home),
                Target::dir(p),
                Size::Unknown,
                Tier::Local,
            ));
        }

        out
    }
}

/// Names whose leading `major.minor[.patch]` version ranks among the `keep`
/// newest. Names without a version are never kept.
pub fn newest_versions(names: &[String], keep: usize) -> Vec<String> {
    let mut versioned: Vec<(Vec<u32>, &String)> = names
        .iter()
        .filter_map(|n| leading_version(n).map(|v| (v, n)))
        .collect();
    versioned.sort_by(|a, b| b.0.cmp(&a.0));
    versioned
        .into_iter()
        .take(keep)
        .map(|(_, n)| n.clone())
        .collect()
}

fn leading_version(name: &str) -> Option<Vec<u32>> {
    let head: String = name
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if head.is_empty() {
        return None;
    }
    let parts: Vec<u32> = head
        .split('.')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    (!parts.is_empty()).then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{ctx, FakeRunner};
    use super::*;
    use crate::runner::RunResult;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn newest_versions_keeps_two_highest_and_ignores_unversioned() {
        let names: Vec<String> = [
            "16.4 (20E247)",
            "17.0.1 (21A340)",
            "15.5 (19F70)",
            "17.2 (21C62)",
            "Symbols",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let keep = newest_versions(&names, 2);
        assert_eq!(keep, vec!["17.2 (21C62)", "17.0.1 (21A340)"]);
    }

    #[test]
    fn scanner_groups_derived_data_and_device_support_but_not_simulators() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let xcode = home.join("Library/Developer/Xcode");
        fs::create_dir_all(xcode.join("DerivedData/App-abc")).unwrap();
        fs::create_dir_all(xcode.join("DerivedData/ModuleCache.noindex")).unwrap();
        fs::create_dir_all(xcode.join("Archives/2026-01-01")).unwrap();
        for v in ["15.5 (19F70)", "16.4 (20E247)", "17.2 (21C62)"] {
            fs::create_dir_all(xcode.join("iOS DeviceSupport").join(v)).unwrap();
        }
        let devices = home.join("Library/Developer/CoreSimulator/Devices");
        fs::create_dir_all(devices.join("AAA/data")).unwrap();
        let runner = FakeRunner::new(&[]);
        let roots: Vec<PathBuf> = vec![];
        let c = ctx(&roots, &[], home, vec![], &runner);

        let found = XcodeScanner.scan(&c);

        let find = |label: &str| {
            found
                .iter()
                .find(|c| c.label == label)
                .unwrap_or_else(|| panic!("{label}: {found:?}"))
        };
        assert_eq!(find("App-abc").group, "DerivedData");
        assert_eq!(find("2026-01-01").tier, Tier::Global);
        assert_eq!(find("17.2 (21C62)").tier, Tier::Global);
        assert_eq!(find("16.4 (20E247)").tier, Tier::Global);
        assert_eq!(find("15.5 (19F70)").tier, Tier::Local);
        assert!(
            !found
                .iter()
                .any(|c| c.target.path().is_some_and(|p| p.starts_with(&devices))),
            "simulators belong to `emulators`: {found:?}"
        );
    }

    #[test]
    fn derived_data_is_global_while_xcode_runs() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join("Library/Developer/Xcode/DerivedData/App-abc")).unwrap();
        let roots: Vec<PathBuf> = vec![];
        let tier = |runner: &FakeRunner| {
            XcodeScanner.scan(&ctx(&roots, &[], home, vec![], runner))[0].tier
        };
        let busy = FakeRunner::new(&["pgrep"]).respond("pgrep", RunResult::success("1".into()));
        let idle =
            FakeRunner::new(&["pgrep"]).respond("pgrep", RunResult::failure(1, String::new()));
        assert_eq!(tier(&busy), Tier::Global);
        assert_eq!(tier(&idle), Tier::Local);
        assert_eq!(tier(&FakeRunner::new(&[])), Tier::Global);
    }

    #[test]
    fn no_developer_dir_means_no_candidates() {
        let tmp = TempDir::new().unwrap();
        let runner = FakeRunner::new(&[]);
        let roots: Vec<PathBuf> = vec![];
        let c = ctx(&roots, &[], tmp.path(), vec![], &runner);
        assert!(XcodeScanner.scan(&c).is_empty());
    }
}
