//! Whole emulators: every Android AVD and iOS simulator, sized, unchecked by
//! default. Running ones are never offered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::super::candidate::{Candidate, Category, Freed, Size, Target, Tier};
use super::{child_dirs, process_running, ScanContext, Scanner};

pub struct EmulatorsScanner;

const ANDROID: &str = "Android emulators";
const IOS: &str = "iOS simulators";
/// `device.plist` `state` of a booted simulator.
const BOOTED_STATE: i64 = 3;

impl Scanner for EmulatorsScanner {
    fn category(&self) -> Category {
        Category::Emulators
    }

    fn scan(&self, ctx: &ScanContext) -> Vec<Candidate> {
        let avds = avd_home(&ctx.home, |k| std::env::var(k).ok());
        let mut out = android(ctx, &avds);
        out.extend(ios(
            ctx,
            &ctx.home.join("Library/Developer/CoreSimulator/Devices"),
        ));
        out
    }
}

fn emulator(group: &str, label: String, target: Target) -> Candidate {
    Candidate::new(
        Category::Emulators,
        group,
        label,
        target,
        Size::Unknown,
        Tier::Global,
    )
    .measured()
}

// ---------------------------------------------------------------- Android

/// AVD directory, as the emulator resolves it: `$ANDROID_AVD_HOME`,
/// `$ANDROID_EMULATOR_HOME/avd`, `$ANDROID_USER_HOME/avd`, `~/.android/avd`.
pub fn avd_home(home: &Path, env: impl Fn(&str) -> Option<String>) -> PathBuf {
    let set = |k: &str| env(k).filter(|v| !v.trim().is_empty()).map(PathBuf::from);
    set("ANDROID_AVD_HOME")
        .or_else(|| set("ANDROID_EMULATOR_HOME").map(|p| p.join("avd")))
        .or_else(|| set("ANDROID_USER_HOME").map(|p| p.join("avd")))
        .unwrap_or_else(|| home.join(".android").join("avd"))
}

/// `key=value` pairs of an AVD `.ini`.
fn read_ini(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

fn android(ctx: &ScanContext, avd_home: &Path) -> Vec<Candidate> {
    let Ok(entries) = std::fs::read_dir(avd_home) else {
        return Vec::new();
    };
    let mut inis: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "ini"))
        .collect();
    inis.sort();

    let mut out = Vec::new();
    let mut claimed: Vec<PathBuf> = Vec::new();
    for ini in inis {
        let Some(name) = ini.file_stem().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let kv = read_ini(&ini);
        let dir = kv
            .get("path")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| avd_home.join(format!("{name}.avd")));
        claimed.push(dir.clone());
        if avd_running(ctx, &name) {
            continue;
        }
        ctx.note(&name);
        let label = match kv.get("target") {
            Some(t) => format!("{name} ({t})"),
            None => name.clone(),
        };
        let paths = if dir.is_dir() {
            vec![dir, ini]
        } else {
            vec![ini]
        };
        out.push(emulator(ANDROID, label, Target::Paths(paths)));
    }

    for dir in child_dirs(avd_home) {
        if dir.extension().is_none_or(|e| e != "avd") || claimed.contains(&dir) {
            continue;
        }
        let name = dir
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if avd_running(ctx, &name) {
            continue;
        }
        out.push(emulator(
            ANDROID,
            format!("{name} (orphaned)"),
            Target::dir(dir),
        ));
    }
    out
}

/// `pgrep -f` pattern matching the emulator process of AVD `name` only
/// (`emulator -avd NAME` or `emulator @NAME` spawn `qemu-system-*`).
pub fn avd_process_pattern(name: &str) -> String {
    let escaped: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_string()
            } else {
                format!("\\{c}")
            }
        })
        .collect();
    format!("qemu-system.*(-avd |@){escaped}( |$)")
}

fn avd_running(ctx: &ScanContext, name: &str) -> bool {
    process_running(ctx, &avd_process_pattern(name))
}

// -------------------------------------------------------------------- iOS

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimDevice {
    pub udid: String,
    pub available: bool,
    pub booted: bool,
}

/// Parse `xcrun simctl list devices -j`.
pub fn parse_simctl(json: &str) -> Vec<SimDevice> {
    let v: serde_json::Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    if let Some(devices) = v.get("devices").and_then(|d| d.as_object()) {
        for list in devices.values() {
            for d in list.as_array().into_iter().flatten() {
                let udid = d.get("udid").and_then(|u| u.as_str()).unwrap_or("");
                if udid.is_empty() {
                    continue;
                }
                out.push(SimDevice {
                    udid: udid.to_string(),
                    available: d
                        .get("isAvailable")
                        .and_then(|a| a.as_bool())
                        .unwrap_or(true),
                    booted: d.get("state").and_then(|s| s.as_str()) == Some("Booted"),
                });
            }
        }
    }
    out
}

/// What a simulator's `device.plist` says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlistDevice {
    pub name: String,
    pub runtime: String,
    pub booted: bool,
    pub deleted: bool,
}

/// Parse `plutil -convert xml1 -o - device.plist` (XML, not JSON: JSON
/// conversion fails on the `lastBootedAt` date of any sim booted once).
pub fn parse_device_plist(xml: &str) -> Option<PlistDevice> {
    let name = plist_value(xml, "name", "string")?;
    let runtime = plist_value(xml, "runtime", "string")
        .map(|r| short_runtime(&r))
        .unwrap_or_default();
    let state = plist_value(xml, "state", "integer").and_then(|s| s.parse::<i64>().ok());
    Some(PlistDevice {
        name,
        runtime,
        booted: state == Some(BOOTED_STATE),
        deleted: xml_after_key(xml, "isDeleted").is_some_and(|rest| rest.starts_with("<true/>")),
    })
}

/// Text right after `<key>KEY</key>` (leading whitespace skipped).
fn xml_after_key<'a>(xml: &'a str, key: &str) -> Option<&'a str> {
    let marker = format!("<key>{key}</key>");
    let at = xml.find(&marker)? + marker.len();
    Some(xml[at..].trim_start())
}

/// Unescaped text of the `<TAG>…</TAG>` element following `<key>KEY</key>`.
fn plist_value(xml: &str, key: &str, tag: &str) -> Option<String> {
    let rest = xml_after_key(xml, key)?.strip_prefix(&format!("<{tag}>"))?;
    let end = rest.find(&format!("</{tag}>"))?;
    Some(
        rest[..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// `com.apple.CoreSimulator.SimRuntime.iOS-18-6` → `iOS 18.6`.
pub fn short_runtime(runtime: &str) -> String {
    let tail = runtime.rsplit('.').next().unwrap_or(runtime);
    match tail.split_once('-') {
        Some((platform, version)) => format!("{platform} {}", version.replace('-', ".")),
        None => tail.to_string(),
    }
}

fn ios(ctx: &ScanContext, devices_dir: &Path) -> Vec<Candidate> {
    let dirs = child_dirs(devices_dir);
    if dirs.is_empty() {
        return Vec::new();
    }
    // simctl delete keeps CoreSimulator's device set consistent; without it
    // (no Xcode, license not accepted) the directory is removed instead.
    let simctl: Option<HashMap<String, SimDevice>> = if ctx.runner.which("xcrun").is_some() {
        ctx.note("xcrun simctl list devices");
        let listed = ctx
            .runner
            .run("xcrun", &["simctl", "list", "devices", "-j"], None);
        listed.is_success().then(|| {
            parse_simctl(&listed.stdout)
                .into_iter()
                .map(|d| (d.udid.clone(), d))
                .collect()
        })
    } else {
        None
    };

    let mut out = Vec::new();
    for dir in dirs {
        let udid = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let plist = dir.join("device.plist");
        ctx.note(&udid);
        let read = ctx.runner.run(
            "plutil",
            &["-convert", "xml1", "-o", "-", &plist.to_string_lossy()],
            None,
        );
        let info = read
            .is_success()
            .then(|| parse_device_plist(&read.stdout))
            .flatten()
            .filter(|d| !d.deleted);
        let listed = simctl.as_ref().and_then(|m| m.get(&udid));
        if listed.is_some_and(|d| d.booted) {
            continue;
        }

        let Some(info) = info else {
            out.push(emulator(
                IOS,
                format!("{udid} (orphaned)"),
                Target::dir(dir),
            ));
            continue;
        };
        if info.booted {
            continue;
        }
        let mut detail = info.runtime.clone();
        if listed.is_some_and(|d| !d.available) {
            detail.push_str(", unavailable");
        }
        let label = if detail.is_empty() {
            info.name
        } else {
            format!("{} ({detail})", info.name)
        };
        let target = if listed.is_some() {
            Target::action(
                "xcrun",
                &["simctl", "delete", &udid],
                None,
                Freed::Paths(vec![dir]),
            )
        } else {
            Target::dir(dir)
        };
        out.push(emulator(IOS, label, target));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{ctx, FakeRunner};
    use super::*;
    use crate::runner::RunResult;
    use std::fs;
    use tempfile::TempDir;

    fn scan(home: &Path, runner: &FakeRunner) -> Vec<Candidate> {
        let roots: Vec<PathBuf> = vec![];
        let c = ctx(&roots, &[], home, vec![], runner);
        let mut out = android(&c, &home.join(".android/avd"));
        out.extend(ios(
            &c,
            &home.join("Library/Developer/CoreSimulator/Devices"),
        ));
        out
    }

    fn find<'a>(found: &'a [Candidate], label: &str) -> &'a Candidate {
        found
            .iter()
            .find(|c| c.label == label)
            .unwrap_or_else(|| panic!("{label}: {found:?}"))
    }

    fn avd(home: &Path, name: &str, target: &str) {
        let avd = home.join(".android/avd");
        let dir = avd.join(format!("{name}.avd"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("userdata-qemu.img"), vec![0u8; 64]).unwrap();
        fs::write(
            avd.join(format!("{name}.ini")),
            format!(
                "avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/{name}.avd\ntarget={target}\n",
                dir.display()
            ),
        )
        .unwrap();
    }

    fn idle_pgrep() -> FakeRunner {
        FakeRunner::new(&["pgrep"]).respond("pgrep", RunResult::failure(1, String::new()))
    }

    #[test]
    fn each_avd_is_one_item_with_dir_and_ini() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        avd(home, "Pixel_9", "android-35");
        avd(home, "a11-phone", "android-30");
        let found = scan(home, &idle_pgrep());

        assert_eq!(found.len(), 2, "{found:?}");
        let pixel = find(&found, "Pixel_9 (android-35)");
        assert_eq!(pixel.group, ANDROID);
        assert_eq!(pixel.tier, Tier::Global);
        assert_eq!(pixel.size, Size::Unknown, "measured");
        let Target::Paths(paths) = &pixel.target else {
            panic!("{pixel:?}")
        };
        assert!(paths[0].ends_with(".android/avd/Pixel_9.avd"));
        assert!(paths[1].ends_with(".android/avd/Pixel_9.ini"));
        find(&found, "a11-phone (android-30)");
    }

    #[test]
    fn avd_dir_without_ini_is_orphaned() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join(".android/avd/Ghost.avd")).unwrap();
        let found = scan(home, &idle_pgrep());
        let ghost = find(&found, "Ghost (orphaned)");
        assert!(matches!(ghost.target, Target::Path { .. }));
    }

    #[test]
    fn running_avd_is_not_offered() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        avd(home, "Pixel_9", "android-35");
        avd(home, "a8-small", "android-26");
        let runner = FakeRunner::new(&["pgrep"])
            .respond_if("pgrep", "Pixel_9", RunResult::success("42".into()))
            .respond("pgrep", RunResult::failure(1, String::new()));
        let found = scan(home, &runner);
        let labels: Vec<&str> = found.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["a8-small (android-26)"]);
    }

    #[test]
    fn avd_process_pattern_escapes_and_anchors_name() {
        assert_eq!(
            avd_process_pattern("Pixel_9.x"),
            "qemu-system.*(-avd |@)Pixel_9\\.x( |$)"
        );
    }

    #[test]
    fn avd_home_env_precedence() {
        let home = Path::new("/h");
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(avd_home(home, env(&[])), PathBuf::from("/h/.android/avd"));
        assert_eq!(
            avd_home(home, env(&[("ANDROID_USER_HOME", "/u")])),
            PathBuf::from("/u/avd")
        );
        assert_eq!(
            avd_home(
                home,
                env(&[("ANDROID_USER_HOME", "/u"), ("ANDROID_EMULATOR_HOME", "/e")])
            ),
            PathBuf::from("/e/avd")
        );
        assert_eq!(
            avd_home(
                home,
                env(&[("ANDROID_EMULATOR_HOME", "/e"), ("ANDROID_AVD_HOME", "/a")])
            ),
            PathBuf::from("/a")
        );
        assert_eq!(
            avd_home(home, env(&[("ANDROID_AVD_HOME", " ")])),
            PathBuf::from("/h/.android/avd")
        );
    }

    fn sims(home: &Path, udids: &[&str]) {
        let devices = home.join("Library/Developer/CoreSimulator/Devices");
        for u in udids {
            fs::create_dir_all(devices.join(u).join("data")).unwrap();
            fs::write(devices.join(u).join("device.plist"), b"").unwrap();
        }
    }

    const PLIST_AAA: &str = r#"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\">
<dict>
	<key>isDeleted</key>
	<false/>
	<key>lastBootedAt</key>
	<date>2026-07-08T15:38:19Z</date>
	<key>name</key>
	<string>iPhone 15</string>
	<key>runtime</key>
	<string>com.apple.CoreSimulator.SimRuntime.iOS-17-2</string>
	<key>state</key>
	<integer>1</integer>
</dict>
</plist>"#;
    const PLIST_BBB: &str = r#"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\">
<dict>
	<key>isDeleted</key>
	<false/>
	<key>lastBootedAt</key>
	<date>2026-07-08T15:38:19Z</date>
	<key>name</key>
	<string>Old</string>
	<key>runtime</key>
	<string>com.apple.CoreSimulator.SimRuntime.iOS-15-0</string>
	<key>state</key>
	<integer>1</integer>
</dict>
</plist>"#;
    const PLIST_DDD: &str = r#"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\">
<dict>
	<key>isDeleted</key>
	<false/>
	<key>lastBootedAt</key>
	<date>2026-07-08T15:38:19Z</date>
	<key>name</key>
	<string>Live</string>
	<key>runtime</key>
	<string>com.apple.CoreSimulator.SimRuntime.iOS-17-2</string>
	<key>state</key>
	<integer>3</integer>
</dict>
</plist>"#;

    fn plutil(runner: FakeRunner) -> FakeRunner {
        runner
            .respond_if("plutil", "AAA", RunResult::success(PLIST_AAA.into()))
            .respond_if("plutil", "BBB", RunResult::success(PLIST_BBB.into()))
            .respond_if("plutil", "DDD", RunResult::success(PLIST_DDD.into()))
    }

    #[test]
    fn ios_without_simctl_lists_devices_from_plist_as_dirs() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        sims(home, &["AAA", "BBB", "CCC", "DDD"]);
        let runner = plutil(FakeRunner::new(&["xcrun"]))
            .respond("xcrun", RunResult::failure(69, "license".into()));
        let found = scan(home, &runner);

        let iphone = find(&found, "iPhone 15 (iOS 17.2)");
        assert_eq!(iphone.group, IOS);
        assert_eq!(iphone.tier, Tier::Global);
        assert_eq!(iphone.size, Size::Unknown, "measured");
        assert!(iphone.target.path().is_some_and(|p| p.ends_with("AAA")));
        find(&found, "Old (iOS 15.0)");
        let orphan = find(&found, "CCC (orphaned)");
        assert!(orphan.target.path().is_some_and(|p| p.ends_with("CCC")));
        assert!(
            !found.iter().any(|c| c.label.starts_with("Live")),
            "booted: {found:?}"
        );
    }

    #[test]
    fn ios_with_simctl_deletes_via_simctl_and_marks_unavailable() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        sims(home, &["AAA", "BBB", "DDD"]);
        let listed = r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-17-2":[
            {"udid":"AAA","name":"iPhone 15","isAvailable":true,"state":"Shutdown"},
            {"udid":"BBB","name":"Old","isAvailable":false,"state":"Shutdown"},
            {"udid":"DDD","name":"Live","isAvailable":true,"state":"Booted"}]}}"#;
        let runner =
            plutil(FakeRunner::new(&["xcrun"])).respond("xcrun", RunResult::success(listed.into()));
        let found = scan(home, &runner);

        let iphone = find(&found, "iPhone 15 (iOS 17.2)");
        let Target::Action {
            args,
            freed: Freed::Paths(affects),
            ..
        } = &iphone.target
        else {
            panic!("{iphone:?}")
        };
        assert_eq!(args, &["simctl", "delete", "AAA"]);
        assert!(affects[0].ends_with("AAA"));
        find(&found, "Old (iOS 15.0, unavailable)");
        assert_eq!(found.len(), 2, "{found:?}");
    }

    #[test]
    fn simctl_booted_device_with_unreadable_plist_is_not_offered() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        sims(home, &["FFF"]);
        let listed = r#"{"devices":{"r":[{"udid":"FFF","state":"Booted"}]}}"#;
        let runner = FakeRunner::new(&["xcrun"])
            .respond("xcrun", RunResult::success(listed.into()))
            .respond("plutil", RunResult::failure(1, "bad".into()));
        assert!(scan(home, &runner).is_empty());
    }

    #[test]
    fn deleted_plist_device_is_orphaned() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        sims(home, &["EEE"]);
        let runner = FakeRunner::new(&[]).respond(
            "plutil",
            RunResult::success(
                "<dict><key>isDeleted</key><true/><key>name</key><string>Gone</string></dict>"
                    .into(),
            ),
        );
        let found = scan(home, &runner);
        find(&found, "EEE (orphaned)");
    }

    #[test]
    fn parse_device_plist_reads_xml_with_dates_and_entities() {
        let xml = "<dict><key>lastBootedAt</key><date>2026-07-08T15:38:19Z</date>\
                   <key>name</key><string>Dan&apos;s &amp; iPad</string>\
                   <key>runtime</key><string>com.apple.CoreSimulator.SimRuntime.iOS-26-5</string>\
                   <key>state</key><integer>3</integer></dict>";
        let d = parse_device_plist(xml).unwrap();
        assert_eq!(d.name, "Dan's & iPad");
        assert_eq!(d.runtime, "iOS 26.5");
        assert!(d.booted && !d.deleted);
        assert!(parse_device_plist("garbage").is_none());
    }

    #[test]
    fn short_runtime_formats_platform_and_version() {
        assert_eq!(
            short_runtime("com.apple.CoreSimulator.SimRuntime.iOS-18-6"),
            "iOS 18.6"
        );
        assert_eq!(
            short_runtime("com.apple.CoreSimulator.SimRuntime.watchOS-10-0"),
            "watchOS 10.0"
        );
    }

    #[test]
    fn parse_simctl_reads_availability_and_state() {
        let json = r#"{"devices":{"r":[
            {"udid":"AAA","isAvailable":true,"state":"Booted"},
            {"udid":"BBB","isAvailable":false}]}}"#;
        let got = parse_simctl(json);
        assert_eq!(got.len(), 2);
        assert!(got[0].booted && got[0].available);
        assert!(!got[1].available && !got[1].booted);
        assert!(parse_simctl("not json").is_empty());
    }
}
