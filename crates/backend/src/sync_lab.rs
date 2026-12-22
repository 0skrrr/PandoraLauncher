// TEMPORARY: two computers sync for real through a cloud drive. Never merge this.
// Run it on both, with PANDORA_LAB_CLOUD (a folder in OneDrive), PANDORA_LAB_ROLE (mac or pc) and
// PANDORA_LAB_RUN (the same new name on both).

use std::time::Instant;

use rand::Rng;

use crate::cloud_sync::{scan, two_way_sync, SyncState, SyncSummary};
use crate::recently_deleted::FileBatch;

use super::*;

type Texts = BTreeMap<String, String>;

const WAIT: Duration = Duration::from_secs(15 * 60);

/// What one computer tells the other.
#[derive(Default, Serialize, serde::Deserialize)]
struct Signal {
    /// The files that this computer sees in the cloud folder, with a hash.
    cloud: Texts,
    local: Texts,
    data: BTreeSet<String>,
}

struct Lab {
    role: String,
    other: String,
    root: PathBuf,
    local: PathBuf,
    directories: LauncherDirectories,
    computer: Computer,
    state: SyncState,
    syncs: usize,
    report: Vec<String>,
    failures: usize,
    started: Instant,
}

fn hash(bytes: &[u8]) -> String {
    use sha1::Digest;
    if bytes.len() < 60 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    hex::encode(sha1::Sha1::digest(bytes))
}

fn texts(root: &Path) -> Texts {
    let Ok(scan) = scan(root) else { return Texts::new() };
    scan.files.keys().map(|path| {
        let text = fs::read(scan.path(root, path)).map_or_else(|err| format!("unreadable: {err}"), |bytes| hash(&bytes));
        // OneDrive doesn't always pass on renames of only upper and lower case.
        (path.to_lowercase(), text)
    }).collect()
}

/// Bigger files whose first line shows who wrote them. The rest is random, because OneDrive's
/// checksum (QuickXorHash) is the same for many files that repeat a short text.
fn blob(stamp: &str, size: usize) -> Vec<u8> {
    use rand::{RngCore, SeedableRng};
    let seed = stamp.bytes().fold(7u64, |seed, byte| seed.wrapping_mul(1_000_003).wrapping_add(u64::from(byte)));
    let mut bytes = vec![0; size];
    rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
    let line = format!("{stamp}\n");
    bytes[..line.len()].copy_from_slice(line.as_bytes());
    bytes
}

impl Lab {
    fn new() -> Option<Self> {
        let cloud = PathBuf::from(std::env::var_os("PANDORA_LAB_CLOUD")?);
        let role = std::env::var("PANDORA_LAB_ROLE").unwrap();
        let run = std::env::var("PANDORA_LAB_RUN").unwrap();
        let root = cloud.join("lab").join(&run);
        for folder in ["files", "instances", "signals", "results"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let own = std::env::temp_dir().join(format!("pandora-lab-{run}-{role}"));
        _ = fs::remove_dir_all(&own);
        let directories = LauncherDirectories::new(own.clone().into());
        fs::create_dir_all(&directories.instances_dir).unwrap();
        let instances = LauncherDirectories::new(own.clone().into());
        Some(Self {
            other: if role == "mac" { "pc" } else { "mac" }.into(),
            computer: Computer { directories: instances, cloud: root.join("instances"), deleted: BTreeSet::new(), busy: HashSet::new() },
            local: own.join("synced"), role, root, directories,
            state: SyncState::default(), syncs: 0, report: Vec::new(), failures: 0, started: Instant::now(),
        })
    }

    fn cloud(&self) -> PathBuf {
        self.root.join("files")
    }

    fn is_mac(&self) -> bool {
        self.role == "mac"
    }

    fn say(&mut self, line: String) {
        let line = format!("{:>5}s {line}", self.started.elapsed().as_secs());
        println!("{line}");
        self.report.push(line);
        fs::write(self.root.join("results").join(format!("{}.txt", self.role)), self.report.join("\n")).unwrap();
    }

    fn check(&mut self, what: &str, ok: bool, details: impl FnOnce() -> String) {
        if ok {
            self.say(format!("PASS {what}"));
        } else {
            self.failures += 1;
            self.say(format!("FAIL {what}: {}", details()));
        }
    }

    fn same(&mut self, what: &str, a: &Texts, b: &Texts) {
        let differ: Vec<String> = a.keys().chain(b.keys()).collect::<BTreeSet<_>>().into_iter()
            .filter(|path| a.get(*path) != b.get(*path))
            .map(|path| format!("{path}: {:?} / {:?}", a.get(path), b.get(path))).take(12).collect();
        self.check(what, differ.is_empty(), || differ.join("; "));
    }

    fn sync(&mut self) -> SyncSummary {
        self.syncs += 1;
        let trash = FileBatch::new(&self.directories, &self.local, format!("Synced files {}", self.syncs));
        let summary = two_way_sync(&self.local, &self.root.join("files"), &mut self.state, &|_| false, &trash);
        match summary {
            Ok(summary) => {
                if !summary.failed.is_empty() || !summary.conflicts.is_empty() {
                    self.say(format!("note  sync: failed {:?} conflicts {:?}", summary.failed, summary.conflicts));
                }
                summary
            },
            Err(err) => {
                self.say(format!("note  sync stopped: {err}"));
                SyncSummary { failed: vec![err.to_string()], ..Default::default() }
            },
        }
    }

    fn sync_instances(&mut self) -> Followed {
        // `try_sync` panics on errors for one instance, which real drives cause now and then.
        for attempt in 0..5 {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.computer.try_sync())) {
                Ok(Ok(followed)) => return followed,
                Ok(Err(err)) => self.say(format!("note  instance sync {attempt}: {err}")),
                Err(_) => self.say(format!("note  instance sync {attempt}: errors for one instance")),
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        self.check("instances sync", false, || "failed five times".into());
        Followed::default()
    }

    fn signal(&mut self, name: &str, data: BTreeSet<String>) {
        let mut cloud = texts(&self.cloud());
        cloud.extend(texts(&self.root.join("instances")).into_iter().map(|(path, text)| (format!("//{path}"), text)));
        for (name, _) in list_instances(&self.root.join("instances")).unwrap_or_default() {
            cloud.extend(texts(&self.root.join("instances").join(&name)).into_iter().map(|(path, text)| (format!("//{}/{path}", name.to_lowercase()), text)));
        }
        let signal = Signal { cloud, local: texts(&self.local), data };
        fs::write(self.root.join("signals").join(format!("{name}.{}.json", self.role)), serde_json::to_vec(&signal).unwrap()).unwrap();
    }

    fn wait_signal(&mut self, name: &str) -> Signal {
        let path = self.root.join("signals").join(format!("{name}.{}.json", self.other));
        let start = Instant::now();
        loop {
            if let Some(signal) = read_json(&path) {
                return signal;
            }
            if start.elapsed() > WAIT {
                self.say(format!("FAIL gave up waiting for {name} from {}", self.other));
                panic!("gave up");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Waits until the cloud folder here is what the other computer had when it sent `name`.
    fn wait_cloud(&mut self, name: &str) -> Signal {
        self.wait_cloud_for(name, true)
    }

    /// Without `strict`, files of this computer may still be on their way to the other one.
    fn wait_cloud_for(&mut self, name: &str, strict: bool) -> Signal {
        let signal = self.wait_signal(name);
        let start = Instant::now();
        loop {
            let mut cloud = texts(&self.cloud());
            for (name, _) in list_instances(&self.root.join("instances")).unwrap_or_default() {
                cloud.extend(texts(&self.root.join("instances").join(&name)).into_iter().map(|(path, text)| (format!("//{}/{path}", name.to_lowercase()), text)));
            }
            if cloud == signal.cloud {
                self.say(format!("      {name}: cloud folder matches {} s after the signal", start.elapsed().as_secs()));
                return signal;
            }
            if !strict && start.elapsed() > Duration::from_secs(60) {
                self.say(format!("note  {name}: cloud folders still differ after 60 s"));
                return signal;
            }
            if start.elapsed() > Duration::from_secs(240) {
                self.same(&format!("{name}: cloud folder became the same on both"), &cloud, &signal.cloud);
                return signal;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Both computers have reached this point.
    fn meet(&mut self, name: &str) -> Signal {
        self.signal(name, BTreeSet::new());
        self.wait_signal(name)
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        let path = self.local.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn play(&self, world: &str, stamp: &str, files: usize, size: usize) {
        self.write(&format!("saves/{world}/level.dat"), stamp.as_bytes());
        for i in 0..files {
            self.write(&format!("saves/{world}/region/r.{i}.mca"), &blob(stamp, size + stamp.len()));
        }
    }

    /// Who wrote the files of a world.
    fn stamps(&self, world: &str) -> BTreeSet<String> {
        walkdir::WalkDir::new(self.local.join("saves").join(world)).into_iter().flatten()
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).lines().next().unwrap_or("").to_string()).collect()
    }

    fn worlds(&self) -> Vec<String> {
        let mut worlds: Vec<String> = fs::read_dir(self.local.join("saves")).into_iter().flatten().flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        worlds.sort();
        worlds
    }

    /// Syncs in turns until both computers hold the same.
    fn settle(&mut self, name: &str) {
        for round in 0..4 {
            for mac in [true, false] {
                let step = format!("{name}-{round}-{mac}");
                if mac == self.is_mac() {
                    self.sync();
                    self.signal(&step, BTreeSet::new());
                } else {
                    self.wait_cloud_for(&step, false);
                }
            }
        }
        self.sync();
        let other = self.meet(&format!("{name}-settled"));
        let here = texts(&self.local);
        self.same(&format!("{name}: both computers hold the same files"), &here, &other.local);
    }

    fn trashed(&self) -> BTreeSet<String> {
        texts(&recently_deleted::folder(&self.directories)).into_values().collect()
    }

    fn files(&mut self) {
        // 1. Everything from the Mac reaches the PC.
        let accents = if self.is_mac() { "re\u{301}sume\u{301}.txt" } else { "r\u{e9}sum\u{e9}.txt" };
        if self.is_mac() {
            self.write("options.txt", b"v1");
            self.write("config/Mod.toml", b"mod");
            self.write("config/empty.txt", b"");
            self.write(&format!("config/{accents}"), b"accents");
            self.write("config/a & b [c] (d) 100% #e.txt", b"odd");
            self.write("resourcepacks/pack.zip", &blob("pack", 3_000_000));
            self.write(".voxy/db/CURRENT", b"MANIFEST-1");
            self.write(".voxy/db/MANIFEST-1", b"1");
            self.write(".voxy/db/000001.sst", &blob("sst", 2_000_000));
            self.play("World A", "mac 1", 12, 500_000);
            self.sync();
            self.signal("first", BTreeSet::new());
        } else {
            let first = self.wait_cloud("first");
            self.sync();
            let here = texts(&self.local);
            self.same("first sync: the PC has everything", &here, &first.local);
        }

        // 2. Changes and deletes from the PC reach the Mac.
        if !self.is_mac() {
            self.write("options.txt", b"v2 pc");
            self.write(&format!("config/{accents}"), b"accents pc");
            fs::remove_file(self.local.join("resourcepacks/pack.zip")).unwrap();
            self.play("World A", "pc 1", 12, 500_000);
            self.play("World B", "pc b", 2, 1000);
            let summary = self.sync();
            self.check("PC changes raise no conflict", summary.conflicts.is_empty() && summary.failed.is_empty(), || format!("{summary:?}"));
            self.signal("changes", BTreeSet::new());
        } else {
            let changes = self.wait_cloud("changes");
            let summary = self.sync();
            self.check("no conflict on the Mac", summary.conflicts.is_empty() && summary.failed.is_empty(), || format!("{summary:?}"));
            let here = texts(&self.local);
            self.same("changes and deletes: the Mac has them", &here, &changes.local);
            let trashed = self.trashed();
            self.check("the replaced files are in Recently deleted", trashed.contains("v1") && trashed.contains(&hash(&blob("pack", 3_000_000))), || format!("{trashed:?}"));
        }

        // 2b. New contents with the same size, like region files of a world.
        for (step, stamp) in [("same-size-1", "A"), ("same-size-2", "B"), ("same-size-3", "C")] {
            if self.is_mac() == (step == "same-size-2") {
                std::thread::sleep(Duration::from_secs(5));
                self.write("saves/Same/level.dat", stamp.as_bytes());
                for i in 0..5 {
                    self.write(&format!("saves/Same/region/r.{i}.mca"), &blob(stamp, 1_000_000));
                }
                self.sync();
                self.signal(step, BTreeSet::new());
            } else {
                self.wait_cloud(step);
                self.sync();
                let stamps = self.stamps("Same");
                self.check(&format!("{step}: new contents of the same size arrive"), stamps == BTreeSet::from([stamp.to_string()]), || format!("{stamps:?}"));
            }
            self.meet(&format!("{step}-end"));
        }

        // 3. Renames that only change upper and lower case.
        if self.is_mac() {
            fs::rename(self.local.join("config/Mod.toml"), self.local.join("config/mod.toml")).unwrap();
            fs::rename(self.local.join("saves/World B"), self.local.join("saves/world b")).unwrap();
            self.sync();
            self.signal("case", BTreeSet::new());
        } else {
            let case = self.wait_cloud("case");
            self.sync();
            let here = texts(&self.local);
            self.same("renames of only upper and lower case", &here, &case.local);
            let spelled = |path: &str| fs::read_dir(self.local.join(path)).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
            let (config, saves) = (spelled("config"), spelled("saves"));
            self.say(format!("      after renaming Mod.toml to mod.toml and World B to world b, the PC has {config:?} and {saves:?}"));
        }

        // 4. The same world and file changed on both, synced one after the other.
        self.meet("before-both");
        let role = self.role.clone();
        self.play("World A", &format!("{role} offline"), 12, 500_000);
        self.write("options.txt", format!("offline {role}").as_bytes());
        self.write(".voxy/db/CURRENT", format!("offline {role}").as_bytes());
        self.meet("after-both");
        self.settle("used on both");
        self.kept("used on both", "offline");

        // 5. The same, but both sync at the very same time, so the drive has to deal with it too.
        self.meet("before-same-time");
        self.play("World A", &format!("{role} same time"), 12, 500_000);
        self.write("options.txt", format!("same time {role}").as_bytes());
        self.write("config/both-new.txt", format!("same time new {role}").as_bytes());
        self.play("New world", &format!("{role} same time new"), 6, 200_000);
        self.meet("same-time");
        self.sync();
        self.meet("after-same-time");
        self.settle("synced at the same time");
        self.kept("synced at the same time", "same time");

        // 6. The PC keeps syncing while a new world, and then a played one, is still downloading.
        for (step, stamp) in [("download", "mac big 1"), ("replace", "mac big again")] {
            self.meet(&format!("before-{step}"));
            if self.is_mac() {
                self.play("Big", stamp, 60, 700_000);
                self.sync();
                self.signal(step, BTreeSet::new());
                self.wait_signal(&format!("{step}-done"));
            } else {
                let signal = self.root.join("signals").join(format!("{step}.mac.json"));
                let (mut partial, mut mixed, mut conflicts, mut rounds) = (0, 0, 0, 0);
                let start = Instant::now();
                loop {
                    conflicts += self.sync().conflicts.len();
                    rounds += 1;
                    let count = walkdir::WalkDir::new(self.local.join("saves/Big")).into_iter().flatten().filter(|entry| entry.file_type().is_file()).count();
                    partial += usize::from(count > 0 && count < 61);
                    mixed += usize::from(self.stamps("Big").len() > 1);
                    if (signal.exists() && count == 61 && self.stamps("Big") == BTreeSet::from([stamp.to_string()])) || start.elapsed() > Duration::from_secs(300) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                self.say(format!("      {step}: {rounds} syncs, {partial} with only part of the world, {mixed} with old and new files mixed"));
                self.check(&format!("{step}: no false conflict"), conflicts == 0, || format!("{conflicts} conflicts"));
                let stamps = self.stamps("Big");
                self.check(&format!("{step}: the world arrives whole"), stamps == BTreeSet::from([stamp.to_string()]), || format!("{stamps:?}"));
                self.signal(&format!("{step}-done"), BTreeSet::new());
            }
        }
        self.settle("after downloads");

        // 7. A deleted world.
        if !self.is_mac() {
            fs::remove_dir_all(self.local.join("saves/Big")).unwrap();
            self.sync();
            self.signal("deleted", BTreeSet::new());
        } else {
            self.wait_cloud("deleted");
            self.sync();
            let gone = !self.local.join("saves/Big").exists();
            self.check("a deleted world is gone, with its folder", gone, String::new);
            let trashed = self.trashed();
            self.check("the deleted world is in Recently deleted", trashed.contains("mac big again"), String::new);
        }
        self.settle("after delete");
    }

    /// Checks that both versions of everything are still somewhere, and that no world is a mix.
    fn kept(&mut self, step: &str, stamp: &str) {
        let mut have: BTreeSet<String> = self.trashed();
        have.extend(texts(&self.local).into_values());
        self.signal(&format!("{step}-kept"), have.clone());
        have.extend(self.wait_signal(&format!("{step}-kept")).data);
        let mut wanted = Vec::new();
        for role in ["mac", "pc"] {
            wanted.push(format!("{stamp} {role}"));
            wanted.push(format!("{role} {stamp}"));
            wanted.push(hash(&blob(&format!("{role} {stamp}"), 500_001 + role.len() + stamp.len())));
        }
        wanted.retain(|text| !have.contains(text));
        self.check(&format!("{step}: both versions are kept"), wanted.is_empty(), || format!("missing {wanted:?}"));
        for world in self.worlds() {
            let stamps = self.stamps(&world);
            self.check(&format!("{step}: \"{world}\" isn't a mix"), stamps.len() == 1, || format!("{stamps:?}"));
        }
    }

    /// Which ways of changing a file reach the other computer, without Pandora's sync.
    fn drive(&mut self) {
        const WAYS: [&str; 7] = ["in place", "temp here", "temp here, old time", "temp elsewhere", "delete first", "other size", "copied over"];
        let size = 100_000;
        for writer_is_mac in [false, true] {
            let writer = if writer_is_mac { "mac" } else { "pc" };
            let folder = self.root.join("raw").join(writer);
            let all = |folder: &Path| -> Vec<String> {
                WAYS.iter().map(|way| fs::read(folder.join(way)).map_or("?".into(), |bytes| String::from_utf8_lossy(&bytes[..1.min(bytes.len())]).into_owned())).collect()
            };
            if writer_is_mac == self.is_mac() {
                fs::create_dir_all(&folder).unwrap();
                for way in WAYS {
                    fs::write(folder.join(way), blob("A", size)).unwrap();
                }
                self.signal(&format!("raw-{writer}-a"), BTreeSet::new());
                self.wait_signal(&format!("raw-{writer}-a-seen"));
                std::thread::sleep(Duration::from_secs(10));
                let new = blob("B", size);
                for way in WAYS {
                    let file = folder.join(way);
                    let temp = folder.join(format!("{way}.pandora-sync-tmp"));
                    let elsewhere = self.directories.root_launcher_dir.join("elsewhere");
                    match way {
                        "in place" => fs::write(&file, &new).unwrap(),
                        "other size" => fs::write(&file, blob("B", size + 1)).unwrap(),
                        "temp here" => {
                            fs::write(&temp, &new).unwrap();
                            fs::rename(&temp, &file).unwrap();
                        },
                        "temp here, old time" => {
                            write(temp.clone(), "", 0);
                            fs::write(&temp, &new).unwrap();
                            fs::File::options().write(true).open(&temp).unwrap().set_modified(SystemTime::now() - Duration::from_secs(100_000)).unwrap();
                            fs::rename(&temp, &file).unwrap();
                        },
                        "temp elsewhere" => {
                            fs::write(&elsewhere, &new).unwrap();
                            fs::rename(&elsewhere, &file).unwrap();
                        },
                        "copied over" => {
                            fs::write(&elsewhere, &new).unwrap();
                            fs::copy(&elsewhere, &file).unwrap();
                        },
                        _ => {
                            fs::remove_file(&file).unwrap();
                            std::thread::sleep(Duration::from_secs(5));
                            fs::write(&file, &new).unwrap();
                        },
                    }
                }
                self.signal(&format!("raw-{writer}-b"), BTreeSet::new());
                self.wait_signal(&format!("raw-{writer}-b-seen"));
            } else {
                self.wait_signal(&format!("raw-{writer}-a"));
                let start = Instant::now();
                while all(&folder).iter().any(|text| text != "A") && start.elapsed() < Duration::from_secs(240) {
                    std::thread::sleep(Duration::from_secs(1));
                }
                self.say(format!("      from the {writer}, first contents: {:?}", all(&folder)));
                self.signal(&format!("raw-{writer}-a-seen"), BTreeSet::new());
                self.wait_signal(&format!("raw-{writer}-b"));
                let start = Instant::now();
                while all(&folder).iter().any(|text| text != "B") && start.elapsed() < Duration::from_secs(240) {
                    std::thread::sleep(Duration::from_secs(1));
                }
                let waited = start.elapsed().as_secs();
                for (way, text) in WAYS.iter().zip(all(&folder)) {
                    self.check(&format!("from the {writer}, changed \"{way}\", within {waited} s"), text == "B", || format!("has {text:?}"));
                }
                self.signal(&format!("raw-{writer}-b-seen"), BTreeSet::new());
            }
        }
    }

    fn instances(&mut self) {
        let sorted = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        if self.is_mac() {
            self.computer.create("One");
            self.computer.create("Two");
            self.sync_instances();
            self.signal("i-new", BTreeSet::new());
        } else {
            self.wait_cloud("i-new");
            self.sync_instances();
            let names = self.computer.instances();
            self.check("new instances arrive", names == sorted(&["One", "Two"]), || format!("{names:?}"));
        }
        if !self.is_mac() {
            self.computer.rename("One", "Renamed");
            fs::write(self.computer.instance("Renamed").join(".minecraft/mods/b.jar"), "b").unwrap();
            fs::remove_file(self.computer.instance("Renamed").join(".minecraft/mods/a.jar")).unwrap();
            self.computer.delete("Two");
            self.computer.create("Three");
            self.sync_instances();
            self.signal("i-changed", BTreeSet::new());
        } else {
            self.wait_cloud("i-changed");
            self.sync_instances();
            let names = self.computer.instances();
            self.check("instance rename, delete and add", names == sorted(&["Renamed", "Three"]), || format!("{names:?}"));
            let mods = self.computer.instance("Renamed").join(".minecraft/mods");
            self.check("added and removed mods", mods.join("b.jar").exists() && !mods.join("a.jar").exists(), String::new);
            let trashed = self.computer.recently_deleted();
            self.check("the deleted instance is in Recently deleted", trashed.contains(&"Two".to_string()), || format!("{trashed:?}"));
        }
        // An instance folder that is still downloading must not be taken for a deleted one.
        self.meet("i-before-big");
        if self.is_mac() {
            self.computer.create("Large");
            for i in 0..40 {
                fs::write(self.computer.instance("Large").join(format!(".minecraft/mods/{i}.jar")), blob("jar", 600_000)).unwrap();
            }
            self.sync_instances();
            self.signal("i-big", BTreeSet::new());
            self.wait_signal("i-big-done");
        } else {
            let start = Instant::now();
            let mut rounds = 0;
            loop {
                self.sync_instances();
                rounds += 1;
                let count = fs::read_dir(self.computer.instance("Large").join(".minecraft/mods")).map_or(0, |mods| mods.count());
                if count == 41 || start.elapsed() > Duration::from_secs(300) {
                    self.check("an instance arrives whole while it downloads", count == 41, || format!("{count} of 41 mods"));
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            self.say(format!("      {rounds} instance syncs during the download"));
            self.signal("i-big-done", BTreeSet::new());
        }
        // Both change the same instance and sync at the same time.
        self.meet("i-before-both");
        let role = self.role.clone();
        fs::write(self.computer.instance("Renamed").join(format!(".minecraft/mods/{role}.jar")), &role).unwrap();
        write(self.computer.instance("Renamed").join(".minecraft/saves/W/level.dat"), &role, 0);
        self.meet("i-both");
        self.sync_instances();
        self.meet("i-after-both");
        for round in 0..3 {
            for mac in [true, false] {
                let step = format!("i-settle-{round}-{mac}");
                if mac == self.is_mac() {
                    self.sync_instances();
                    self.signal(&step, BTreeSet::new());
                } else {
                    self.wait_cloud_for(&step, false);
                }
            }
        }
        self.sync_instances();
        let here = texts(&self.computer.instance("Renamed").join(".minecraft"));
        let values: BTreeSet<&String> = here.values().collect();
        self.check("both computers' mods are there", here.contains_key("mods/mac.jar") && here.contains_key("mods/pc.jar"), || format!("{here:?}"));
        self.check("both computers' worlds are there", here.iter().filter(|(path, _)| path.starts_with("saves/")).count() >= 2
            && values.contains(&"mac".to_string()) && values.contains(&"pc".to_string()), || format!("{here:?}"));
        self.signal("i-end", here.iter().map(|(path, text)| format!("{path}={text}")).collect());
        let other = self.wait_signal("i-end").data;
        let mine: BTreeSet<String> = here.iter().map(|(path, text)| format!("{path}={text}")).collect();
        self.check("instances: both computers hold the same", mine == other, || format!("{:?}", mine.symmetric_difference(&other)));
    }

    /// Both change random things and sync at random times, without waiting for each other.
    fn chaos(&mut self, minutes: f64) {
        self.meet("chaos");
        let mut rng = rand::thread_rng();
        // Contents that this computer wrote, and contents it saw and then replaced or deleted.
        let (mut wrote, mut replaced) = (BTreeSet::new(), BTreeSet::new());
        let (mut mixed, mut syncs, start) = (0, 0, Instant::now());
        while start.elapsed() < Duration::from_secs_f64(minutes * 60.0) {
            for _ in 0..rng.gen_range(0..4) {
                // Another length each time: the same size within two seconds counts as no change.
                let stamp = format!("chaos {} {}{}", self.role, wrote.len(), "x".repeat(wrote.len() % 7));
                let i = rng.gen_range(0..4);
                match rng.gen_range(0..10) {
                    0..=4 => {
                        let path = format!("config/chaos{i}.txt");
                        replaced.extend(read(self.local.join(&path)));
                        self.write(&path, stamp.as_bytes());
                        wrote.insert(stamp);
                    },
                    5 => {
                        let path = self.local.join(format!("config/chaos{i}.txt"));
                        replaced.extend(read(path.clone()));
                        _ = fs::remove_file(path);
                    },
                    _ => {
                        let world = format!("Chaos {i}");
                        let stamps = self.stamps(&world);
                        if stamps.len() > 1 {
                            mixed += 1;
                            self.say(format!("note  \"{world}\" is a mix: {stamps:?}"));
                        }
                        replaced.extend(stamps);
                        self.play(&world, &stamp, 3, 100_000);
                        wrote.insert(stamp);
                    },
                }
            }
            if rng.gen_bool(0.7) {
                self.sync();
                syncs += 1;
            }
            std::thread::sleep(Duration::from_millis(rng.gen_range(200..8000)));
        }
        self.say(format!("      chaos: {} edits, {syncs} syncs, {mixed} worlds were a mix when played", wrote.len()));
        self.meet("chaos-end");
        self.settle("chaos");

        let mut have = self.trashed();
        have.extend(texts(&self.local).into_values());
        let gone: BTreeSet<String> = wrote.iter().filter(|text| !have.contains(*text)).cloned().collect();
        self.signal("chaos-have", have);
        self.signal("chaos-replaced", replaced.clone());
        let theirs = self.wait_signal("chaos-have").data;
        let their_replaced = self.wait_signal("chaos-replaced").data;
        let lost: Vec<&String> = gone.iter().filter(|text| !theirs.contains(*text) && !replaced.contains(*text) && !their_replaced.contains(*text)).collect();
        self.check("chaos: nothing that this computer wrote is lost", lost.is_empty(), || format!("{lost:?}"));
        for world in self.worlds() {
            let stamps = self.stamps(&world);
            self.check(&format!("chaos: \"{world}\" isn't a mix"), stamps.len() == 1, || format!("{stamps:?}"));
        }
    }
}

#[test]
fn lab() {
    let Some(mut lab) = Lab::new() else { return };
    lab.say(format!("{} is ready", lab.role));
    lab.meet("start");
    let minutes = std::env::var("PANDORA_LAB_CHAOS").ok().and_then(|text| text.parse().ok()).unwrap_or(8.0);
    let parts: [(&str, &dyn Fn(&mut Lab)); 4] = [("drive", &Lab::drive), ("files", &Lab::files), ("instances", &Lab::instances), ("chaos", &|lab| lab.chaos(minutes))];
    for (name, part) in parts {
        lab.say(format!("== {name}"));
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| part(&mut lab))).is_err() {
            lab.check(name, false, || "stopped half way".into());
        }
    }
    lab.say(format!("DONE, {} failed", lab.failures));
    assert_eq!(lab.failures, 0);
}
