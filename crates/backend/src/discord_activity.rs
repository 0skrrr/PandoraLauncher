//! Shows on Discord that you're playing, through the connection that the Discord app offers to
//! programs on the same computer. Only the name of the instance, the Minecraft
//! version, the mod loader and the time are sent.

use std::{
    io::{self, Read, Write},
    sync::{
        LazyLock, Mutex,
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bridge::{discord::APP_ID, instance::InstanceID};
use serde_json::json;

use crate::BackendState;

/// How often to look whether Discord was started, or closed, while a game is running.
const RETRY: Duration = Duration::from_secs(15);

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Playing {
    id: InstanceID,
    name: String,
    version: String,
    loader: &'static str,
}

/// What Discord should show, and where changes go.
static CURRENT: LazyLock<Mutex<(Option<Playing>, Option<Sender<Option<Playing>>>)>> = LazyLock::new(Default::default);

/// Tells Discord when a game started or stopped. Called every second.
pub fn tick(backend: &BackendState) {
    let Some(app_id) = APP_ID else {
        return;
    };
    let playing = if backend.config.lock().get().discord_activity {
        backend
            .instance_state
            .write()
            .instances
            .iter_mut()
            .find(|instance| !instance.processes.is_empty())
            .map(|instance| {
                let configuration = instance.configuration.get();
                Playing {
                    id: instance.id,
                    name: instance.name.to_string(),
                    version: configuration.minecraft_version.to_string(),
                    loader: configuration.loader.pretty_name(),
                }
            })
    } else {
        None
    };

    let mut current = CURRENT.lock().unwrap();
    if current.0 == playing {
        return;
    }
    current.0 = playing.clone();
    let sender = current.1.get_or_insert_with(|| {
        let (sender, changes) = channel::<Option<Playing>>();
        std::thread::spawn(move || {
            let mut playing: Option<(Playing, u64)> = None;
            let mut discord = None;
            loop {
                // Without a game there's nothing to do until the next change.
                let change = if playing.is_some() {
                    changes.recv_timeout(RETRY)
                } else {
                    changes.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                match change {
                    Ok(change) => playing = change.map(|change| (change, now())),
                    Err(RecvTimeoutError::Timeout) => {},
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                let Some((playing, since)) = &playing else {
                    // Discord takes the activity away when the connection closes.
                    discord = None;
                    continue;
                };
                if discord.is_none() {
                    discord = connect().and_then(|mut discord| handshake(&mut discord, app_id).map(|()| discord)).ok();
                }
                if let Some(connection) = &mut discord
                    && let Err(error) = show(connection, playing, *since)
                {
                    log::info!("Lost the connection to Discord: {error}");
                    discord = None;
                }
            }
        });
        sender
    });
    _ = sender.send(playing);
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or(0)
}

#[cfg(unix)]
fn connect() -> io::Result<std::os::unix::net::UnixStream> {
    let folder = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(std::env::var_os)
        .unwrap_or_else(|| "/tmp".into());
    let folder = std::path::Path::new(&folder);
    // The last two are Discord from Flathub and from the Snap Store.
    for folder in [
        folder.to_path_buf(),
        folder.join("app/com.discordapp.Discord"),
        folder.join("snap.discord"),
    ] {
        for number in 0..10 {
            if let Ok(stream) = std::os::unix::net::UnixStream::connect(folder.join(format!("discord-ipc-{number}"))) {
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                return Ok(stream);
            }
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

#[cfg(windows)]
fn connect() -> io::Result<std::fs::File> {
    (0..10)
        .find_map(|number| {
            std::fs::File::options()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\discord-ipc-{number}"))
                .ok()
        })
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

fn handshake(discord: &mut (impl Read + Write), app_id: &str) -> io::Result<()> {
    send(discord, HANDSHAKE, &json!({ "v": 1, "client_id": app_id }))
}

/// Discord refuses the whole activity if a line has fewer than 2 or more than 128 characters.
fn lines(playing: &Playing) -> (String, String) {
    let game = format!("Minecraft {}", playing.version);
    let name = playing.name.trim();
    if name.chars().count() < 2 {
        return (game, playing.loader.into());
    }
    (name.chars().take(128).collect(), format!("{game}, {}", playing.loader))
}

fn show(discord: &mut (impl Read + Write), playing: &Playing, since: u64) -> io::Result<()> {
    let (details, state) = lines(playing);
    send(
        discord,
        FRAME,
        &json!({
            "cmd": "SET_ACTIVITY",
            "nonce": uuid::Uuid::new_v4().to_string(),
            "args": {
                "pid": std::process::id(),
                "activity": {
                    "details": details,
                    "state": state,
                    "timestamps": { "start": since },
                },
            },
        }),
    )
}

/// Sends one message and waits for the answer. Every message has its kind and length in front.
fn send(discord: &mut (impl Read + Write), kind: u32, message: &serde_json::Value) -> io::Result<()> {
    let message = message.to_string();
    let mut frame = Vec::with_capacity(message.len() + 8);
    frame.extend(kind.to_le_bytes());
    frame.extend((message.len() as u32).to_le_bytes());
    frame.extend(message.as_bytes());
    discord.write_all(&frame)?;

    let mut header = [0; 8];
    discord.read_exact(&mut header)?;
    let [kind, length] = [0, 4].map(|start| u32::from_le_bytes(header[start..start + 4].try_into().unwrap()));
    if length > 1 << 20 {
        return Err(io::Error::other("Discord sent an answer that is too long"));
    }
    let mut answer = vec![0; length as usize];
    discord.read_exact(&mut answer)?;
    let answer = String::from_utf8_lossy(&answer);
    if kind == CLOSE {
        return Err(io::Error::other(format!("Discord refused: {answer}")));
    }
    if serde_json::from_str::<serde_json::Value>(&answer).is_ok_and(|answer| answer["evt"] == "ERROR") {
        log::warn!("Discord didn't show the activity: {answer}");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };

    use bridge::instance::InstanceID;

    use super::{CLOSE, FRAME, HANDSHAKE, Playing, handshake, show};

    /// Reads one message and answers it like Discord does.
    fn answer(discord: &mut UnixStream, kind: u32, answer: &str) -> (u32, serde_json::Value) {
        let mut header = [0; 8];
        discord.read_exact(&mut header).unwrap();
        let mut message = vec![0; u32::from_le_bytes(header[4..].try_into().unwrap()) as usize];
        discord.read_exact(&mut message).unwrap();
        discord.write_all(&kind.to_le_bytes()).unwrap();
        discord.write_all(&(answer.len() as u32).to_le_bytes()).unwrap();
        discord.write_all(answer.as_bytes()).unwrap();
        (
            u32::from_le_bytes(header[..4].try_into().unwrap()),
            serde_json::from_slice(&message).unwrap(),
        )
    }

    #[test]
    fn talks_to_discord() {
        let (mut pandora, mut discord) = UnixStream::pair().unwrap();
        let discord = std::thread::spawn(move || {
            let hello = answer(&mut discord, FRAME, r#"{"cmd":"DISPATCH","evt":"READY"}"#);
            let activity = answer(&mut discord, FRAME, r#"{"cmd":"SET_ACTIVITY","evt":null}"#);
            answer(&mut discord, CLOSE, r#"{"code":4000,"message":"Invalid Client ID"}"#);
            (hello, activity)
        });
        let playing = Playing {
            id: InstanceID::dangling(),
            name: "Survival".into(),
            version: "1.21.11".into(),
            loader: "Fabric",
        };
        handshake(&mut pandora, "123").unwrap();
        show(&mut pandora, &playing, 1000).unwrap();
        assert!(show(&mut pandora, &playing, 1000).is_err());

        let (hello, activity) = discord.join().unwrap();
        assert_eq!(hello.0, HANDSHAKE);
        assert_eq!(hello.1["client_id"], "123");
        assert_eq!(activity.0, FRAME);
        assert_eq!(activity.1["args"]["activity"]["details"], "Survival");
        assert_eq!(activity.1["args"]["activity"]["state"], "Minecraft 1.21.11, Fabric");
        assert_eq!(activity.1["args"]["activity"]["timestamps"]["start"], 1000);
    }

    #[test]
    fn lines_have_a_length_discord_accepts() {
        let lines = |name: &str| {
            super::lines(&Playing {
                id: InstanceID::dangling(),
                name: name.into(),
                version: "1.21.11".into(),
                loader: "Fabric",
            })
        };
        assert_eq!(lines("A"), ("Minecraft 1.21.11".into(), "Fabric".into()));
        assert_eq!(lines(&"ä".repeat(200)).0.chars().count(), 128);
    }
}
