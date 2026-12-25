//! Whose skins you met. The game only keeps the picture, but its log has the names of players who
//! joined or said something. Mojang tells which skin each of them wears now, and the game names
//! the file after that skin. Players who changed their skin since can't be found.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use bridge::modal_action::ModalAction;
use regex::Regex;
use reqwest::StatusCode;
use sha1::{Digest, Sha1};

use crate::{
    BackendState,
    directories::LauncherDirectories,
    skins_met::{files, load, save},
};

/// File name of a skin to the players who wear it.
pub type Names = BTreeMap<String, BTreeSet<Arc<str>>>;

const LOOKUP: &str = "https://api.minecraftservices.com/minecraft/profile/lookup/bulk/byname";
const PROFILE: &str = "https://sessionserver.mojang.com/session/minecraft/profile/";
/// The most names Mojang takes at once.
const AT_ONCE: usize = 10;
/// Mojang allows about 200 profiles a minute.
const PAUSE: Duration = Duration::from_millis(350);
const MOST_NAMES: usize = 1000;

#[derive(serde::Deserialize)]
struct Player {
    id: String,
    name: Arc<str>,
}

pub fn path(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join("skin_names.json")
}

/// The logs in this folder and when they were written.
pub fn logs(folder: &Path) -> Vec<(std::time::SystemTime, PathBuf)> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name();
            let is_log = name.to_str().is_some_and(|name| name.ends_with(".log") || name.ends_with(".log.gz"));
            is_log.then(|| Some((file.metadata().ok()?.modified().ok()?, file.path()))).flatten()
        })
        .collect()
}

/// Looks up the players in these logs, and returns how many skins got a name.
pub async fn find(
    client: reqwest::Client,
    directories: Arc<LauncherDirectories>,
    logs: Vec<PathBuf>,
    modal_action: &ModalAction,
) -> Result<usize, Arc<str>> {
    let tracker = modal_action.push_tracker("Reading the logs".into());
    let skins: HashSet<String> = files(&directories).map(|(name, ..)| name).collect();
    if skins.is_empty() {
        return Ok(0);
    }
    let names = tokio::task::spawn_blocking(move || names_in_logs(&logs)).await.unwrap_or_default();
    tracker.set_title("Asking Mojang for the skins of players".into());
    tracker.set_total(names.len());

    let mut found = 0;
    for names in names.chunks(AT_ONCE) {
        let mut wearing = Vec::new();
        let players = players(&client, names).await?;
        // Also if none of them are players, or it would ask for the next names right away.
        tokio::time::sleep(PAUSE).await;
        for player in players {
            wearing.extend(
                skin_files(&client, &player.id)
                    .await?
                    .into_iter()
                    .flatten()
                    .filter(|file| skins.contains(file))
                    .map(|file| (file, player.name.clone())),
            );
            tokio::time::sleep(PAUSE).await;
        }
        tracker.add_count(names.len());
        if !wearing.is_empty() {
            found += remember(&path(&directories), wearing);
        }
    }
    Ok(found)
}

async fn players(client: &reqwest::Client, names: &[String]) -> Result<Vec<Player>, Arc<str>> {
    let response = client.post(LOOKUP).json(names).send().await.map_err(unreachable)?;
    match response.status() {
        // It doesn't like one of the names.
        StatusCode::BAD_REQUEST => Ok(Vec::new()),
        status if status.is_success() => response.json().await.map_err(unreachable),
        status => Err(refused(status)),
    }
}

/// The names the file of the player's skin can have.
async fn skin_files(client: &reqwest::Client, id: &str) -> Result<Option<[String; 2]>, Arc<str>> {
    let response = client.get(format!("{PROFILE}{id}")).send().await.map_err(unreachable)?;
    if !response.status().is_success() {
        return Err(refused(response.status()));
    }
    let profile = response.text().await.map_err(unreachable)?;
    Ok(BackendState::extract_skin_url_from_profile(&profile).map(|url| file_names(&url)))
}

fn unreachable(err: reqwest::Error) -> Arc<str> {
    log::error!("Can't look up players: {err:?}");
    "Mojang can't be reached".into()
}

fn refused(status: StatusCode) -> Arc<str> {
    log::error!("Can't look up players: status {status}");
    if status == StatusCode::TOO_MANY_REQUESTS {
        "Mojang only allows a number of players at once. Try again in ten minutes".into()
    } else {
        format!("Mojang answered with status {status}").into()
    }
}

/// The picture's own name in old versions of the game, and since then the SHA-1 of its characters.
fn file_names(url: &str) -> [String; 2] {
    let hash = url.rsplit('/').next().unwrap_or(url);
    let characters: Vec<u8> = hash.encode_utf16().flat_map(u16::to_le_bytes).collect();
    [hex::encode(Sha1::digest(characters)), hash.to_owned()]
}

/// Returns how many of the skins had no name before.
fn remember(path: &Path, wearing: Vec<(String, Arc<str>)>) -> usize {
    let _guard = crate::skins_met::WRITING.lock();
    let mut names: Names = load(path);
    let before = names.len();
    for (file, player) in wearing {
        names.entry(file).or_default().insert(player);
    }
    save(path, &names);
    names.len() - before
}

/// The names in the newest logs first, each once.
fn names_in_logs(logs: &[PathBuf]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for log in logs {
        let Ok(file) = std::fs::File::open(log) else { continue };
        let mut reader: Box<dyn BufRead> = if log.extension().is_some_and(|extension| extension == "gz") {
            Box::new(BufReader::new(flate2::read::GzDecoder::new(file)))
        } else {
            Box::new(BufReader::new(file))
        };
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            if let Some(name) = name_in_line(&String::from_utf8_lossy(&line))
                && seen.insert(name.to_ascii_lowercase())
            {
                names.push(name);
                if names.len() == MOST_NAMES {
                    return names;
                }
            }
            line.clear();
        }
    }
    names
}

/// The player who joined, left, died or said something. It can be another word, but then no player
/// with that name wears a skin that is here.
fn name_in_line(line: &str) -> Option<String> {
    /// Colours, and what servers put around names: ranks, times and worlds.
    static AROUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"§.|\[[^\]]*\]|\([^)]*\)|\{[^}]*\}").unwrap());
    static DID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\W*([A-Za-z0-9_]{3,16})\s+(?:joined|left|was|fell|drowned|died|burned|blew|has|whispers)\b")
            .unwrap()
    });
    static SAID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[^:>»➜→]{0,60}?\b([A-Za-z0-9_]{3,16})[^\w:>»➜→]*[:>»➜→]").unwrap());
    if let Some((_, user)) = line.split_once("Setting user: ") {
        return Some(user.trim().to_owned()).filter(|user| {
            // One name that Mojang doesn't allow makes it refuse the others too.
            (3..=16).contains(&user.len()) && user.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        });
    }
    let (_, chat) = line.split_once("[CHAT] ")?;
    let chat = AROUND.replace_all(chat, "");
    let name = DID.captures(&chat).or_else(|| SAID.captures(&chat))?;
    Some(name[1].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_scan::tests::TempDir;

    #[test]
    fn names_are_found_in_chat() {
        let name = |line: &str| name_in_line(&format!("[12:30:45] [Render thread/INFO]: {line}\r\n"));
        for line in [
            "Setting user: Alex_1",
            "[CHAT] Alex_1 joined the game",
            "[CHAT] Alex_1 (formerly known as Alex) joined the game",
            "[CHAT] <Alex_1> hi: all",
            "[CHAT] §7[§6VIP§7] Alex_1§f: hi",
            "[CHAT] [12:30] Alex_1 [Survival] » hi",
            "[CHAT] Owner Alex_1: hi",
            "[CHAT] Alex_1 whispers to you: hi",
            "[CHAT] Alex_1 was slain by Zombie",
            "[CHAT] Alex_1 has made the advancement [Stone Age]",
        ] {
            assert_eq!(name(line).as_deref(), Some("Alex_1"), "{line}");
        }
        assert_eq!(name("Loaded: 5 mods"), None);
        assert_eq!(name("Setting user: Not-A-Player"), None);
        assert_eq!(name("[CHAT] Welcome to the server"), None);
    }

    #[test]
    fn logs_are_read_newest_first() {
        use std::io::Write;
        let dir = TempDir::new(line!());
        let packed = dir.path().join("2026-12-01-1.log.gz");
        let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(&packed).unwrap(), Default::default());
        gz.write_all(b"[CHAT] <Steve> hi\n[CHAT] <Alex> hi\n").unwrap();
        gz.finish().unwrap();
        let latest = dir.path().join("latest.log");
        std::fs::write(&latest, b"\xff\xfe\n[CHAT] <alex> hi\n[CHAT] <alex> bye").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "[CHAT] <Bob> hi").unwrap();
        assert_eq!(logs(dir.path()).len(), 2);
        assert_eq!(names_in_logs(&[latest, packed]), ["alex", "Steve"]);
    }

    #[test]
    fn a_skin_has_the_name_the_game_gives_it() {
        // The first one is from the game's own library (Guava's `hashUnencodedChars`).
        let hash = "83cee5ca6afcdb171285aa00e8049c297b2dbeba0efb8ff970a5677a1b644032";
        assert_eq!(
            file_names(&format!("http://textures.minecraft.net/texture/{hash}")),
            ["bf7af750fc37e1e1cbb8f0fbcc886cfa6891f729", hash]
        );
    }

    #[test]
    fn players_with_the_same_skin_are_kept() {
        let dir = TempDir::new(line!());
        let path = dir.path().join("skin_names.json");
        assert_eq!(remember(&path, vec![("aa".into(), "Steve".into()), ("bb".into(), "Bob".into())]), 2);
        assert_eq!(remember(&path, vec![("aa".into(), "Alex".into())]), 0);
        assert_eq!(
            load::<Names>(&path)["aa"].iter().map(|name| &**name).collect::<Vec<_>>(),
            ["Alex", "Steve"]
        );
    }
}
