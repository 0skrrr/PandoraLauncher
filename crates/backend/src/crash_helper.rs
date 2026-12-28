//! Works out why a game crashed, from its log, its crash report and Java's own crash log.
//!
//! The patterns follow the messages of Fabric Loader (`Messages.properties`), NeoForge and Forge
//! (`ModSorter`, `en_us.json`), Mixin and the JVM.

use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use bridge::{
    crash::{CrashCause, CrashMod, CrashReport, WeakGraphics},
    message::MessageToFrontend,
    version_fix::short_version,
};
use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use schema::loader::Loader;

use crate::{BackendState, instance::Instance};

/// Logs can be huge, and what matters for a crash is at the end.
const MAX_READ: u64 = 4 * 1024 * 1024;

/// More causes than this don't help, fixing the first ones usually changes the rest.
const MAX_CAUSES: usize = 5;

/// Looks into a game that just exited by itself, and tells the frontend if it crashed.
pub fn check_exit(backend: &Arc<BackendState>, instance: &mut Instance) {
    let started = instance
        .stats
        .get()
        .last_played_unix_ms
        .and_then(|ms| u64::try_from(ms).ok())
        .map_or(SystemTime::UNIX_EPOCH, |ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms));
    let mut configuration = instance.configuration.get().clone();
    crate::launch::apply_global_launch_defaults(&mut configuration, backend.config.lock().get());
    let memory_max = configuration.memory.filter(|memory| memory.enabled).map(|memory| memory.max);
    let id = instance.id;
    let dot_minecraft = instance.dot_minecraft_path.clone();
    let is_fabric = configuration.loader == Loader::Fabric;
    let backend = backend.clone();
    tokio::task::spawn_blocking(move || {
        let mut report = inspect(&dot_minecraft, started);
        report.memory_max = memory_max;
        log::info!("The game crashed. Likely causes: {:?}", report.causes);
        let conflicts = crate::version_fix::conflicts(&report.causes);
        report.finds_versions = is_fabric && !conflicts.is_empty();
        let (finds_versions, log) = (report.finds_versions, report.file.clone());
        backend.send.send(MessageToFrontend::InstanceCrashed { id, report });
        if finds_versions {
            let loader_version = log.as_deref().and_then(read_end).as_deref().and_then(fabric_version);
            crate::version_fix::look(backend, id, conflicts, loader_version);
        }
    });
}

fn inspect(dot_minecraft: &Path, started: SystemTime) -> CrashReport {
    let log_path = dot_minecraft.join("logs").join("latest.log");
    let log = is_newer(&log_path, started).then(|| read_end(&log_path)).flatten();
    let report_path = newest_file(&dot_minecraft.join("crash-reports"), "crash-", ".txt", started);
    let report = report_path.as_deref().and_then(read_end);
    let jvm_path = newest_file(dot_minecraft, "hs_err_pid", ".log", started);
    let jvm = jvm_path.as_deref().and_then(read_end);

    CrashReport {
        causes: find_causes(
            log.as_deref().unwrap_or(""),
            report.as_deref().unwrap_or(""),
            jvm.as_deref().unwrap_or(""),
        ),
        description: report.as_deref().and_then(describe),
        file: report_path.or(jvm_path).or(log.map(|_| log_path)).map(Into::into),
        memory_max: None,
        finds_versions: false,
        weak_graphics: report.as_deref().and_then(weak_graphics),
    }
}

fn is_newer(path: &Path, than: SystemTime) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| modified >= than)
}

fn newest_file(folder: &Path, prefix: &str, suffix: &str, after: SystemTime) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(suffix))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .filter(|(modified, _)| *modified >= after)
        .max()
        .map(|(_, path)| path)
}

fn read_end(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_READ))).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_READ).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The "Description" line of a crash report, with the error below it.
fn describe(report: &str) -> Option<Arc<str>> {
    let mut lines = report.lines().skip_while(|line| !line.starts_with("Description: "));
    let description = lines.next()?.trim_start_matches("Description: ").trim();
    let error = lines.find(|line| !line.trim().is_empty()).unwrap_or("").trim();
    let error: String = error.chars().take(300).collect();
    Some(if error.is_empty() {
        description.into()
    } else {
        format!("{description}: {error}").into()
    })
}

macro_rules! regex {
    ($pattern:expr) => {{
        static REGEX: Lazy<Regex> = Lazy::new(|| Regex::new($pattern).unwrap());
        &*REGEX
    }};
}

/// The version of Fabric Loader, from the first line of the log.
fn fabric_version(log: &str) -> Option<String> {
    let captures = regex!(r"Loading Minecraft [^\n]*? with Fabric Loader (\S+)").captures(log)?;
    Some(captures[1].to_string())
}

/// Fabric names a mod as `mod 'Sodium' (sodium)`, or just `sodium` when it isn't installed.
const FABRIC_BY: &str = r"(?i)mod '(?P<by_name>[^\n]+?)' \((?P<by>[\w.-]+)\) (?P<by_version>\S+) ";
const FABRIC_OTHER: &str = r"(?:(?:mod )?'(?P<other_name>[^\n]+?)' \((?P<other>[\w.-]+)\)|(?P<other_id>[\w.-]+)), ";

fn crash_mod(captures: &Captures, id: &str, name: &str) -> Option<CrashMod> {
    Some(CrashMod {
        id: captures.name(id)?.as_str().into(),
        name: captures.name(name).map(|name| name.as_str().into()),
    })
}

fn only_id(id: &str) -> CrashMod {
    CrashMod {
        id: id.into(),
        name: None,
    }
}

fn find_causes(log: &str, report: &str, jvm: &str) -> Vec<CrashCause> {
    let mut causes = Vec::new();
    let mut add = |cause: CrashCause| {
        if !causes.contains(&cause) {
            causes.push(cause)
        }
    };

    for text in [report, log, jvm] {
        if regex!(r"java\.lang\.OutOfMemoryError: (Java heap space|GC overhead limit exceeded)").is_match(text) {
            add(CrashCause::OutOfMemory);
        }
    }

    for text in [report, log] {
        // Class file version 52 is Java 8, 65 is Java 21.
        if let Some(captures) =
            regex!(r"UnsupportedClassVersionError: [^\n]*class file version (\d+)\.\d+[^\n]* up to (\d+)\.")
                .captures(text)
            && let (Ok(needs), Ok(has)) = (captures[1].parse::<u32>(), captures[2].parse::<u32>())
        {
            add(CrashCause::JavaTooOld {
                needs: needs.saturating_sub(44),
                has: has.saturating_sub(44),
            });
        }
    }

    // Fabric: "Mod 'Iris' (iris) 1.8 requires version 0.6 or later of mod 'Sodium' (sodium), but only the wrong version is present: 0.5!"
    static FABRIC_DEPENDS: Lazy<Regex> = Lazy::new(|| {
        Regex::new(&format!(
        r"{FABRIC_BY}requires (?P<range>[^\n]+?) of {FABRIC_OTHER}(?:which is (?P<missing>missing)|but only the wrong versions? (?:is|are) present: (?P<has>[^\n]+?)!)"
    )).unwrap()
    });
    static FABRIC_BREAKS: Lazy<Regex> = Lazy::new(|| {
        Regex::new(&format!(r"{FABRIC_BY}is incompatible with (?P<range>[^\n]+?) of {FABRIC_OTHER}(?:yet|but)(?:[^\n]+? present: (?P<has>[^\n]+?)!)?")).unwrap()
    });
    for captures in FABRIC_DEPENDS.captures_iter(log) {
        let (Some(by), Some(needs)) = (
            crash_mod(&captures, "by", "by_name"),
            crash_mod(&captures, "other", "other_name").or_else(|| crash_mod(&captures, "other_id", "other_name")),
        ) else {
            continue;
        };
        // Fabric treats Java as a mod: "requires version 21 or later of 'OpenJDK 64-Bit Server VM' (java), but only the wrong version is present: 17!"
        if &*needs.id == "java"
            && let Some(has) = captures.name("has")
            && let (Some(needs), Some(has)) = (first_number(&captures["range"]), first_number(has.as_str()))
            && needs > has
        {
            add(CrashCause::JavaTooOld { needs, has });
            continue;
        }
        add(match captures.name("has") {
            Some(has) => CrashCause::WrongVersion {
                by,
                needs,
                range: captures["range"].into(),
                has: has.as_str().into(),
            },
            None => CrashCause::MissingMod { by, needs },
        });
    }
    for captures in FABRIC_BREAKS.captures_iter(log) {
        if let (Some(a), Some(b)) = (
            crash_mod(&captures, "by", "by_name"),
            crash_mod(&captures, "other", "other_name").or_else(|| crash_mod(&captures, "other_id", "other_name")),
        ) {
            let version = |name| captures.name(name).map_or("", |version| short_version(version.as_str())).into();
            add(CrashCause::Incompatible {
                a,
                b,
                a_version: version("by_version"),
                b_version: version("has"),
                range: captures["range"].into(),
            });
        }
    }

    // NeoForge and Forge
    for captures in
        regex!(r"Mod ID: '([^']+)', Requested by: '([^']+)', Expected range: '([^']+)', Actual version: '([^']+)'")
            .captures_iter(log)
    {
        let (needs, by) = (only_id(&captures[1]), only_id(&captures[2]));
        add(if &captures[4] == "[MISSING]" {
            CrashCause::MissingMod { by, needs }
        } else {
            CrashCause::WrongVersion {
                by,
                needs,
                range: readable_range(&captures[3]).into(),
                has: captures[4].into(),
            }
        });
    }
    for captures in regex!(r"Mod ID: '([^']+)' from mod files: ([^\n]+)").captures_iter(log) {
        add(CrashCause::Duplicate {
            id: captures[1].into(),
            files: captures[2].split(',').map(|file| file.trim().into()).collect(),
        });
    }

    for text in [report, log] {
        for captures in regex!(r"File (?:[^\n]*[/\\])?([^/\\\n]+?\.jar) (?:is not a valid mod file|is not a jar file|is for|is a \w+ mod and cannot be loaded|is an incompatible version)").captures_iter(text) {
            add(CrashCause::BrokenFile { file: captures[1].into() });
        }
        for captures in
            regex!(r"(?:zip END header not found|error in opening zip file|zip file is empty)[^\n]*?([^/\\\n:]+\.jar)")
                .captures_iter(text)
        {
            add(CrashCause::BrokenFile {
                file: captures[1].trim().into(),
            });
        }

        // Fabric entry points, Mixin errors and mods that Forge failed to load
        for captures in regex!(r"due to errors, provided by '([\w.-]+)'").captures_iter(text) {
            add(CrashCause::ModFailed(only_id(&captures[1])));
        }
        for captures in regex!(r"MixinApplyError: Mixin \[[^\]\n]*? from mod ([\w.-]+)\]").captures_iter(text) {
            add(CrashCause::ModFailed(only_id(&captures[1])));
        }
        for captures in regex!(r"Failure message: (?:§.)*([^\n(]+?) \(([\w.-]+)\) (?:has failed to load correctly|encountered an error|has class loading errors)").captures_iter(text) {
            add(CrashCause::ModFailed(CrashMod { id: captures[2].into(), name: Some(captures[1].into()) }));
        }
    }

    if is_graphics_driver(jvm)
        || regex!(r"driver does not appear to support OpenGL|Pixel format not accelerated|GLFW error 6554[23]")
            .is_match(log)
    {
        add(CrashCause::GraphicsDriver);
    }

    if causes.is_empty() {
        causes.extend(
            mods_in_stack_trace(report)
                .into_iter()
                .take(3)
                .map(|id| CrashCause::ModInvolved(only_id(&id))),
        );
    }
    causes.truncate(MAX_CAUSES);
    causes
}

fn first_number(text: &str) -> Option<u32> {
    text.split(|c: char| !c.is_ascii_digit()).find(|part| !part.is_empty())?.parse().ok()
}

/// Turns a Maven version range such as `[1.2,)` into words.
fn readable_range(range: &str) -> String {
    let inner = range.trim_matches(['[', ']', '(', ')']);
    match inner.split_once(',') {
        Some((from, "")) => format!("version {from} or later"),
        Some(("", to)) => format!("any version up to {to}"),
        Some((from, to)) if !to.contains(',') => format!("a version from {from} to {to}"),
        None if !inner.is_empty() => format!("version {inner}"),
        _ => format!("version {range}"),
    }
}

/// Whether Java's own crash log says that the crash happened inside a graphics driver.
fn is_graphics_driver(jvm: &str) -> bool {
    regex!(r"(?mi)^# Problematic frame:\r?\n# \w+\s+\[(?:nvoglv|atio|atig|amdvlk|ig\w*icd|libnvidia|libGLX|libgallium|radeonsi|iris_dri|AppleIntel|AMDRadeon|AppleMetalOpenGL|GLEngine|libGL)").is_match(jvm)
}

/// Compares the graphics that the game used with the graphics cards of the computer, which are both in
/// a crash report: `Backend API: <name> GL version ...` and `Graphics card #0 name: <name>`.
fn weak_graphics(report: &str) -> Option<WeakGraphics> {
    let used = regex!(r"(?m)^\s*Backend API: ([^\r\n]+?)(?: GL version [^\r\n]*)?\r?$")
        .captures(report)?
        .get(1)?
        .as_str();
    let is_built_in = regex!(r"(?i)\bIntel\b.*\b(?:U?HD|Iris)\b|\bIntel\b.*\bArc(?:\(TM\))? Graphics|Radeon(?:\(TM\))?(?: Vega \d+| \d{3}M)? Graphics").is_match(used);
    if !is_built_in {
        return None;
    }
    let is_card = regex!(r"(?i)NVIDIA|GeForce|Radeon(?:\(TM\))? (?:RX|Pro|R[579])\b|\bArc(?:\(TM\))? (?:Pro )?[AB]\d");
    let better = regex!(r"Graphics card #\d+ name: ([^\r\n]+)")
        .captures_iter(report)
        .find_map(|captures| captures.get(1).map(|name| name.as_str().trim()).filter(|name| is_card.is_match(name)))?;
    Some(WeakGraphics {
        used: used.into(),
        better: better.into(),
    })
}

/// The mods named in a crash report's stack trace, the ones closest to the cause first.
fn mods_in_stack_trace(report: &str) -> Vec<String> {
    let trace = report.split("A detailed walkthrough of the error").next().unwrap_or("");
    let mut seen = BTreeSet::new();
    let mut mods = Vec::new();
    // The last "Caused by" is where it went wrong.
    for part in trace.split("Caused by: ").collect::<Vec<_>>().into_iter().rev() {
        // Fabric's Mixin puts the mod id in method names, as in `handler$zbf000$sodium$render`.
        // NeoForge puts it in front of the class, as in `TRANSFORMER/create@6.0.1/com.simibubi`.
        for captures in regex!(r"\$[a-z]{3}[0-9a-z]{3}\$([\w-]+?)\$|TRANSFORMER/([\w.-]+)@").captures_iter(part) {
            let id = captures.get(1).or(captures.get(2)).map_or("", |id| id.as_str());
            let is_game =
                matches!(id, "" | "minecraft" | "forge" | "neoforge" | "fabricloader") || id.starts_with("fabric-");
            if !is_game && seen.insert(id.to_string()) {
                mods.push(id.to_string());
            }
        }
    }
    mods
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: &str, name: &str) -> CrashMod {
        CrashMod {
            id: id.into(),
            name: Some(name.into()),
        }
    }

    #[test]
    fn fabric_dependencies() {
        let log = "\
[12:00:00] [main/ERROR]: Incompatible mods found!
net.fabricmc.loader.impl.FormattedException: Some of your mods are incompatible with the game or each other!
A potential solution has been determined, this may resolve your problem:
\t - Install fabric-api, any version.
\t - Replace mod 'Sodium' (sodium) 0.5.0 with version 0.6.0 or later.
More details:
\t - Mod 'Mod Menu' (modmenu) 13.0.3 requires any version of fabric-api, which is missing!
\t - Mod 'Iris' (iris) 1.8.8 requires version 0.6.0 or later of mod 'Sodium' (sodium), but only the wrong version is present: 0.5.0!
\t - Mod 'Old Mod' (oldmod) 1.0 requires version 1.20.1 of 'Minecraft' (minecraft), but only the wrong version is present: 1.21.1!
\t - Mod 'Indium' (indium) 1.0 is incompatible with any version of mod 'Sodium' (sodium), yet a conflicting version is present: 0.6.0!
\t - Mod 'Iris' (iris) 1.8.8 recommends any version of sodium-extra, which is missing!
";
        assert_eq!(
            find_causes(log, "", ""),
            vec![
                CrashCause::MissingMod {
                    by: named("modmenu", "Mod Menu"),
                    needs: only_id("fabric-api")
                },
                CrashCause::WrongVersion {
                    by: named("iris", "Iris"),
                    needs: named("sodium", "Sodium"),
                    range: "version 0.6.0 or later".into(),
                    has: "0.5.0".into()
                },
                CrashCause::WrongVersion {
                    by: named("oldmod", "Old Mod"),
                    needs: named("minecraft", "Minecraft"),
                    range: "version 1.20.1".into(),
                    has: "1.21.1".into()
                },
                CrashCause::Incompatible {
                    a: named("indium", "Indium"),
                    b: named("sodium", "Sodium"),
                    a_version: "1.0".into(),
                    b_version: "0.6.0".into(),
                    range: "any version".into(),
                },
            ]
        );
    }

    #[test]
    fn neoforge_dependencies_and_duplicates() {
        let log = "\
[main/ERROR] [net.neoforged.fml.loading.ModSorter/LOADING]: Missing or unsupported mandatory dependencies:
\tMod ID: 'geckolib', Requested by: 'mowziesmobs', Expected range: '[4.4,)', Actual version: '[MISSING]'
\tMod ID: 'neoforge', Requested by: 'create', Expected range: '[21.1.100,21.2)', Actual version: '21.1.50'
[main/ERROR]: Found duplicate mods:
\tMod ID: 'jei' from mod files: jei-19.1.jar, jei-19.2.jar
";
        assert_eq!(
            find_causes(log, "", ""),
            vec![
                CrashCause::MissingMod {
                    by: only_id("mowziesmobs"),
                    needs: only_id("geckolib")
                },
                CrashCause::WrongVersion {
                    by: only_id("create"),
                    needs: only_id("neoforge"),
                    range: "a version from 21.1.100 to 21.2".into(),
                    has: "21.1.50".into()
                },
                CrashCause::Duplicate {
                    id: "jei".into(),
                    files: vec!["jei-19.1.jar".into(), "jei-19.2.jar".into()]
                },
            ]
        );
    }

    #[test]
    fn mods_that_fail_while_starting() {
        let log = "java.lang.RuntimeException: Could not execute entrypoint stage 'main' due to errors, provided by 'badmod' at 'com.example.BadMod'!";
        assert_eq!(find_causes(log, "", ""), vec![CrashCause::ModFailed(only_id("badmod"))]);

        let report = "Caused by: org.spongepowered.asm.mixin.transformer.throwables.MixinApplyError: Mixin [sodium-extra.mixins.json:MixinFog from mod sodium-extra] from phase [DEFAULT] in config [sodium-extra.mixins.json] FAILED during APPLY";
        assert_eq!(find_causes("", report, ""), vec![CrashCause::ModFailed(only_id("sodium-extra"))]);

        let report = "-- Mod loading issue for: create --\nDetails:\n\tFailure message: Create (create) has failed to load correctly\n";
        assert_eq!(find_causes("", report, ""), vec![CrashCause::ModFailed(named("create", "Create"))]);
    }

    #[test]
    fn memory_java_and_graphics() {
        assert_eq!(
            find_causes("java.lang.OutOfMemoryError: Java heap space", "", ""),
            vec![CrashCause::OutOfMemory]
        );
        let log = "java.lang.UnsupportedClassVersionError: com/example/Mod has been compiled by a more recent version of the Java Runtime (class file version 65.0), this version of the Java Runtime only recognizes class file versions up to 61.0";
        assert_eq!(find_causes(log, "", ""), vec![CrashCause::JavaTooOld { needs: 21, has: 17 }]);
        let log = "\t - Mod 'Sodium' (sodium) 0.6.0 requires version 21 or later of 'OpenJDK 64-Bit Server VM' (java), but only the wrong version is present: 17!";
        assert_eq!(find_causes(log, "", ""), vec![CrashCause::JavaTooOld { needs: 21, has: 17 }]);
        // Older Java would be needed, so Pandora's own isn't the answer.
        let log = "\t - Mod 'Old' (old) 1.0 requires any version before 17 of 'OpenJDK 64-Bit Server VM' (java), but only the wrong version is present: 21!";
        assert!(matches!(&find_causes(log, "", "")[..], [CrashCause::WrongVersion { .. }]));
        let jvm = "# JRE version: 21\n# Problematic frame:\n# C  [nvoglv64.dll+0x1234]\n#\n";
        assert_eq!(find_causes("", "", jvm), vec![CrashCause::GraphicsDriver]);
        let jvm = "# Problematic frame:\n# V  [libjvm.so+0x1234]\n#\n";
        assert_eq!(find_causes("", "", jvm), vec![]);
    }

    #[test]
    fn built_in_graphics() {
        let report = |used: &str, cards: &[&str]| {
            let cards: String = cards
                .iter()
                .enumerate()
                .map(|(index, card)| {
                    format!("\tGraphics card #{index} name: {card}\n\tGraphics card #{index} vendor: x\n")
                })
                .collect();
            format!(
                "-- System Details --\n{cards}\tBackend library: LWJGL version 3.3.3\n\tBackend API: {used} GL version 3.2.0 x, x\n\tWindow size: 1x1\n"
            )
        };
        let found = |used: &str, cards: &[&str]| {
            weak_graphics(&report(used, cards)).map(|found| (found.used.to_string(), found.better.to_string()))
        };
        let (intel, nvidia) = ("Intel(R) UHD Graphics 630", "NVIDIA GeForce RTX 3060 Laptop GPU");
        assert_eq!(found(intel, &[intel, nvidia]), Some((intel.into(), nvidia.into())));
        for used in [
            "Mesa Intel(R) Iris(R) Xe Graphics (TGL GT2)",
            "AMD Radeon(TM) Graphics",
            "AMD Radeon 780M Graphics",
            "AMD Radeon(TM) Vega 8 Graphics",
        ] {
            assert!(found(used, &["TU117M [GeForce GTX 1650 Mobile]"]).is_some(), "{used}");
        }
        assert!(found("AMD Radeon(TM) Graphics", &["AMD Radeon(TM) Graphics", "AMD Radeon RX 7600"]).is_some());
        // The right one is in use, or it's the only one.
        assert!(found("NVIDIA GeForce RTX 3060 Laptop GPU/PCIe/SSE2", &[intel, nvidia]).is_none());
        assert!(found("AMD Radeon RX 7600", &["AMD Radeon(TM) Graphics", "AMD Radeon RX 7600"]).is_none());
        assert!(found(intel, &[intel]).is_none());
        assert!(weak_graphics("Description: x").is_none());
    }

    #[test]
    fn mods_in_the_stack_trace_are_only_involved() {
        let report = "\
---- Minecraft Crash Report ----
Description: Rendering overlay

java.lang.NullPointerException: Cannot invoke \"Object.toString()\"
\tat net.minecraft.class_310.handler$zbf000$fabric-screen-api-v1$tick(class_310.java:5000)
\tat net.minecraft.class_310.handler$zcd001$entityculling$render(class_310.java:5001)
Caused by: java.lang.IllegalStateException
\tat net.minecraft.class_757.redirect$zza000$iris$draw(class_757.java:1)

A detailed walkthrough of the error, its code path and all known details is as follows:
\tat net.minecraft.class_1.handler$zbf000$unrelated$tick(class_1.java:1)
";
        assert_eq!(
            find_causes("", report, ""),
            vec![
                CrashCause::ModInvolved(only_id("iris")),
                CrashCause::ModInvolved(only_id("entityculling"))
            ]
        );
        assert_eq!(
            describe(report).as_deref(),
            Some("Rendering overlay: java.lang.NullPointerException: Cannot invoke \"Object.toString()\"")
        );
    }

    #[test]
    fn only_files_of_this_session_count() {
        let folder = std::env::temp_dir().join(format!("pandora-crash-helper-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("logs")).unwrap();
        std::fs::write(folder.join("logs/latest.log"), "java.lang.OutOfMemoryError: Java heap space").unwrap();
        let now = SystemTime::now();
        assert_eq!(inspect(&folder, now - Duration::from_secs(60)).causes, vec![CrashCause::OutOfMemory]);
        let later = inspect(&folder, now + Duration::from_secs(60));
        assert!(later.causes.is_empty() && later.file.is_none());
        _ = std::fs::remove_dir_all(&folder);
    }
}
