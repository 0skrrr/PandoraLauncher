//! Reads the chunks of a world to find out which mods it needs and where nobody spent time, and
//! removes the chunks where nobody did. Minecraft makes those again when someone goes there.
//!
//! Chunks are in region files of 32 by 32: a table with the place of each chunk, a table with
//! times, then the chunks in sectors of 4 KiB. See <https://minecraft.wiki/w/Region_file_format>.

use std::{
    collections::{BTreeSet, HashSet},
    io::{self, Read},
    path::{Path, PathBuf},
};

use memchr::memmem;
use rayon::prelude::*;
use walkdir::WalkDir;

const SECTOR: usize = 4096;
const CHUNKS: usize = 1024;
/// One minute. Minecraft counts the time players spent near a chunk in ticks.
const VISITED_TICKS: i64 = 60 * 20;
/// How many chunks around a visited one stay.
const KEEP_AROUND: i32 = 2;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub chunks: usize,
    pub unvisited: usize,
    pub unvisited_size: u64,
    /// The part before the `:` in the names of what's in the world, without `minecraft`.
    pub namespaces: BTreeSet<String>,
}

fn read_u32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// The sectors of the chunk at `index`. `Err` if the table points outside the file.
fn sectors(region: &[u8], index: usize) -> Result<Option<&[u8]>, ()> {
    let place = read_u32(region, index * 4).ok_or(())?;
    if place == 0 {
        return Ok(None);
    }
    let (start, len) = ((place >> 8) * SECTOR, (place & 0xff) * SECTOR);
    let end = (start + len).min(region.len());
    if start < 2 * SECTOR || start >= end {
        Err(())
    } else {
        Ok(Some(&region[start..end]))
    }
}

/// The data of a chunk, or `None` if it's in a format this doesn't know or in a file of its own.
fn decompress(sectors: &[u8]) -> Option<Vec<u8>> {
    let len = read_u32(sectors, 0)?;
    let (format, data) = sectors.get(4..4 + len)?.split_first()?;
    let mut chunk = Vec::new();
    match format {
        1 => flate2::read::GzDecoder::new(data).read_to_end(&mut chunk).ok()?,
        2 => flate2::read::ZlibDecoder::new(data).read_to_end(&mut chunk).ok()?,
        3 => return Some(data.to_vec()),
        _ => return None,
    };
    Some(chunk)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visited {
    Yes,
    No,
    /// Can't be read, or doesn't say.
    Unknown,
}

/// Whether someone was near the chunk for long.
fn visited(chunk: &[u8]) -> Visited {
    // A long (4) with a name of 13 letters. Finding it like this works for every version, while
    // the place in the chunk differs.
    const INHABITED_TIME: &[u8] = b"\x04\x00\x0dInhabitedTime";
    let mut times = memmem::find_iter(chunk, INHABITED_TIME)
        .filter_map(|at| Some(i64::from_be_bytes(chunk.get(at + INHABITED_TIME.len()..)?.get(..8)?.try_into().ok()?)))
        .peekable();
    if times.peek().is_none() {
        Visited::Unknown
    } else if times.all(|time| time < VISITED_TICKS) {
        Visited::No
    } else {
        Visited::Yes
    }
}

/// Whether something in the blocks of a chunk only gets there because of a player.
fn has_player_blocks(chunk: &[u8]) -> bool {
    // Signs, and a lit nether portal.
    const BLOCKS: [&[u8]; 3] = [
        b"\x08\x00\x02id\x00\x0eminecraft:sign",
        b"\x08\x00\x02id\x00\x16minecraft:hanging_sign",
        b"\x08\x00\x04Name\x00\x17minecraft:nether_portal",
    ];
    has_items(chunk) || BLOCKS.iter().any(|block| memmem::find(chunk, block).is_some())
}

/// Whether a creature in a chunk is tamed or has a name.
fn has_player_creatures(entities: &[u8]) -> bool {
    // An array of numbers (11), and a name of any type.
    has_items(entities)
        || memmem::find(entities, b"\x0b\x00\x05Owner").is_some()
        || memmem::find(entities, b"\x00\x0aCustomName").is_some()
}

/// Whether there are items in a container. One that Minecraft made has a `LootTable` instead,
/// until a player opens it.
fn has_items(nbt: &[u8]) -> bool {
    // A list (9) of compounds (10), then how many there are.
    const ITEMS: &[u8] = b"\x09\x00\x05Items\x0a";
    memmem::find_iter(nbt, ITEMS).any(|at| read_u32(nbt, at + ITEMS.len()).is_some_and(|count| count > 0))
}

struct Chunk {
    index: usize,
    size: usize,
    /// Whether it can go if there's nothing around it that has to stay.
    can_go: bool,
    /// Whether the chunks around it have to stay.
    keeps_others: bool,
}

/// The chunks of a region file.
struct Region {
    path: PathBuf,
    x: i32,
    z: i32,
    chunks: Vec<Chunk>,
}

impl Region {
    /// `None` if it isn't clear where the region is.
    fn read(path: &Path, region: &[u8], decompressed: impl Fn(&[u8]) -> Option<Vec<u8>>) -> Option<Self> {
        let mut parts = path.file_name()?.to_str()?.strip_prefix("r.")?.strip_suffix(".mca")?.split('.');
        let (x, z) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        let entities = entities_path(path).and_then(|path| std::fs::read(path).ok()).unwrap_or_default();
        let chunks = (0..CHUNKS)
            .filter_map(|index| {
                let data = sectors(region, index).ok().flatten()?;
                let chunk = decompressed(data);
                let visited = chunk.as_deref().map_or(Visited::Unknown, visited);
                let has_traces = chunk.as_deref().is_some_and(has_player_blocks)
                    || sectors(&entities, index)
                        .ok()
                        .flatten()
                        .and_then(decompress)
                        .is_some_and(|entities| has_player_creatures(&entities));
                Some(Chunk {
                    index,
                    size: data.len(),
                    can_go: visited == Visited::No && !has_traces,
                    keeps_others: visited == Visited::Yes || has_traces,
                })
            })
            .collect();
        Some(Self {
            path: path.to_path_buf(),
            x,
            z,
            chunks,
        })
    }

    fn position(&self, chunk: &Chunk) -> (i32, i32) {
        (self.x * 32 + chunk.index as i32 % 32, self.z * 32 + chunk.index as i32 / 32)
    }
}

/// The file with the creatures of a region file.
fn entities_path(region: &Path) -> Option<PathBuf> {
    Some(region.parent()?.parent()?.join("entities").join(region.file_name()?))
}

/// The chunks that can go, for each region file. Minecraft only writes down how long players were
/// near a chunk when something in the chunk changes, so the time can be too low where someone just
/// built something. That's why chunks around the visited ones stay, and ones with traces of players.
fn unvisited(regions: &[Region]) -> Vec<(&Region, Vec<&Chunk>)> {
    let mut keep = HashSet::new();
    for region in regions {
        let dimension = region.path.parent();
        for chunk in region.chunks.iter().filter(|chunk| chunk.keeps_others) {
            let (x, z) = region.position(chunk);
            for x in x - KEEP_AROUND..=x + KEEP_AROUND {
                keep.extend((z - KEEP_AROUND..=z + KEEP_AROUND).map(|z| (dimension, x, z)));
            }
        }
    }
    regions
        .iter()
        .map(|region| {
            let dimension = region.path.parent();
            (
                region,
                region
                    .chunks
                    .iter()
                    .filter(|chunk| {
                        let (x, z) = region.position(chunk);
                        chunk.can_go && !keep.contains(&(dimension, x, z))
                    })
                    .collect(),
            )
        })
        .collect()
}

/// Adds the namespaces of blocks (`Name`), and of items, creatures and block entities (`id`).
fn add_namespaces(nbt: &[u8], namespaces: &mut BTreeSet<String>) {
    // Strings (8) with names of 4 and 2 letters.
    for key in [&b"\x08\x00\x04Name"[..], b"\x08\x00\x02id"] {
        for at in memmem::find_iter(nbt, key) {
            let Some((len, rest)) = nbt[at + key.len()..].split_first_chunk() else {
                continue;
            };
            let Some(name) = rest.get(..u16::from_be_bytes(*len) as usize) else {
                continue;
            };
            let Some((namespace, _)) = std::str::from_utf8(name).ok().and_then(|name| name.split_once(':')) else {
                continue;
            };
            let is_valid = !namespace.is_empty()
                && namespace.bytes().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.'));
            if is_valid && namespace != "minecraft" && !namespaces.contains(namespace) {
                namespaces.insert(namespace.to_string());
            }
        }
    }
}

fn files(world: &Path) -> Vec<PathBuf> {
    WalkDir::new(world)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .collect()
}

fn is_region_file(path: &Path, folder: &str) -> bool {
    path.extension().is_some_and(|extension| extension == "mca")
        && path.parent().and_then(Path::file_name).is_some_and(|name| name == folder)
}

/// Reads the whole world, until `cancelled`.
pub fn scan(world: &Path, cancelled: &(dyn Fn() -> bool + Sync)) -> io::Result<Scan> {
    let scans = files(world)
        .into_par_iter()
        .map(|path| {
            let mut namespaces = BTreeSet::new();
            let mut region_chunks = None;
            if cancelled() {
                return Err(io::Error::other("Cancelled"));
            }
            if is_region_file(&path, "region") {
                let region = std::fs::read(&path)?;
                let all_namespaces = std::cell::RefCell::new(BTreeSet::new());
                region_chunks = Region::read(&path, &region, |data| {
                    let chunk = decompress(data)?;
                    add_namespaces(&chunk, &mut all_namespaces.borrow_mut());
                    Some(chunk)
                });
                namespaces = all_namespaces.into_inner();
            } else if is_region_file(&path, "entities") {
                let region = std::fs::read(&path)?;
                for chunk in (0..CHUNKS)
                    .filter_map(|index| sectors(&region, index).ok().flatten())
                    .filter_map(decompress)
                {
                    add_namespaces(&chunk, &mut namespaces);
                }
            // The folder has another name since Minecraft 26.1.
            } else if path.extension().is_some_and(|extension| extension == "dat")
                && path
                    .parent()
                    .is_some_and(|parent| parent.ends_with("playerdata") || parent.ends_with("players/data"))
            {
                let mut nbt = Vec::new();
                if flate2::read::GzDecoder::new(std::fs::File::open(&path)?).read_to_end(&mut nbt).is_ok() {
                    add_namespaces(&nbt, &mut namespaces);
                }
            }
            Ok((namespaces, region_chunks))
        })
        .collect::<io::Result<Vec<_>>>()?;

    let mut scan = Scan::default();
    let mut regions = Vec::new();
    for (namespaces, region) in scans {
        scan.namespaces.extend(namespaces);
        regions.extend(region);
    }
    scan.chunks = regions.iter().map(|region| region.chunks.len()).sum();
    for chunk in unvisited(&regions).into_iter().flat_map(|(_, chunks)| chunks) {
        scan.unvisited += 1;
        scan.unvisited_size += chunk.size as u64;
    }
    Ok(scan)
}

/// The region file without some chunks, or `None` if no chunks are left.
fn without_chunks(region: &[u8], remove: &[usize]) -> Result<Option<Vec<u8>>, ()> {
    let mut new = vec![0; 2 * SECTOR];
    for index in 0..CHUNKS {
        let Some(sectors) = sectors(region, index)? else {
            continue;
        };
        if remove.contains(&index) {
            continue;
        }
        let place = ((new.len() / SECTOR) << 8) | sectors.len().div_ceil(SECTOR);
        new[index * 4..][..4].copy_from_slice(&(place as u32).to_be_bytes());
        let time = SECTOR + index * 4;
        new[time..][..4].copy_from_slice(&region[time..][..4]);
        new.extend_from_slice(sectors);
        new.resize(new.len().next_multiple_of(SECTOR), 0);
    }
    Ok((new.len() > 2 * SECTOR).then_some(new))
}

/// Removes the chunks where nobody spent time, with the creatures and points of interest in them.
/// Files that can't be read are left alone.
pub fn trim(world: &Path) -> io::Result<()> {
    let regions = files(world)
        .into_par_iter()
        .filter(|path| is_region_file(path, "region"))
        .map(|path| Ok(Region::read(&path, &std::fs::read(&path)?, decompress)))
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    unvisited(&regions).into_par_iter().try_for_each(|(region, chunks)| {
        let path = &region.path;
        let remove: Vec<usize> = chunks.iter().map(|chunk| chunk.index).collect();
        if remove.is_empty() || without_chunks(&std::fs::read(path)?, &remove).is_err() {
            return Ok(());
        }
        let (Some(dimension), Some(filename)) = (path.parent().and_then(Path::parent), path.file_name()) else {
            return Ok(());
        };
        // The chunks go last: creatures without a chunk are harmless, but a chunk that's made
        // again gets new ones.
        for folder in ["entities", "poi", "region"] {
            let path = dimension.join(folder).join(filename);
            let Ok(region) = std::fs::read(&path) else { continue };
            match without_chunks(&region, &remove) {
                Ok(Some(new)) => crate::fs::write_safe(&path, &new)?,
                Ok(None) => std::fs::remove_file(&path)?,
                Err(()) => {},
            }
        }
        Ok(())
    })
}

#[cfg(test)]
pub mod tests {
    use std::io::Write;

    use super::*;

    pub struct TempDir(PathBuf);

    impl TempDir {
        /// `line` keeps the tests apart.
        pub fn new(line: u32) -> Self {
            let path = std::env::temp_dir().join(format!("pandora-worlds-{line}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn string(key: &str, value: &str) -> Vec<u8> {
        let mut nbt = vec![8];
        for text in [key, value] {
            nbt.extend((text.len() as u16).to_be_bytes());
            nbt.extend(text.as_bytes());
        }
        nbt
    }

    fn chunk(block: &str, seconds: i64, size: usize) -> Vec<u8> {
        let mut nbt = string("Name", block);
        nbt.extend(b"\x04\x00\x0dInhabitedTime");
        nbt.extend((seconds * 20).to_be_bytes());
        // Doesn't compress, so big chunks need more sectors.
        let mut state = 1u32;
        nbt.extend((0..size).map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        }));
        nbt
    }

    fn region(chunks: &[(usize, Vec<u8>)]) -> Vec<u8> {
        let mut region = vec![0; 2 * SECTOR];
        for (index, chunk) in chunks {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(chunk).unwrap();
            let data = encoder.finish().unwrap();
            let place = ((region.len() / SECTOR) << 8) | (data.len() + 5).div_ceil(SECTOR);
            region[index * 4..][..4].copy_from_slice(&(place as u32).to_be_bytes());
            region[SECTOR + index * 4..][..4].copy_from_slice(&(*index as u32).to_be_bytes());
            region.extend((data.len() as u32 + 1).to_be_bytes());
            region.push(2);
            region.extend(data);
            region.resize(region.len().next_multiple_of(SECTOR), 0);
        }
        region
    }

    fn read(path: &Path) -> Vec<(usize, Vec<u8>)> {
        let region = std::fs::read(path).unwrap();
        (0..CHUNKS)
            .filter_map(|index| Some((index, decompress(sectors(&region, index).unwrap()?).unwrap())))
            .collect()
    }

    /// A world with two visited chunks and three that aren't.
    pub fn make_world(world: &Path) {
        for folder in ["region", "entities", "DIM-1/region"] {
            std::fs::create_dir_all(world.join(folder)).unwrap();
        }
        std::fs::write(
            world.join("region/r.0.0.mca"),
            region(&[
                (0, chunk("minecraft:stone", 5000, 9000)),
                (100, chunk("create:shaft", 3, 5000)),
                (1023, chunk("farmersdelight:stove", 61, 10)),
            ]),
        )
        .unwrap();
        std::fs::write(
            world.join("entities/r.0.0.mca"),
            region(&[
                (0, string("id", "minecraft:cow")),
                (100, string("id", "alexsmobs:bear")),
            ]),
        )
        .unwrap();
        std::fs::write(
            world.join("DIM-1/region/r.-1.0.mca"),
            region(&[
                (5, chunk("minecraft:netherrack", 0, 10)),
                (6, chunk("minecraft:netherrack", 59, 10)),
            ]),
        )
        .unwrap();
        std::fs::create_dir_all(world.join("players/data")).unwrap();
        let mut player = flate2::write::GzEncoder::new(
            std::fs::File::create(world.join("players/data/a.dat")).unwrap(),
            flate2::Compression::fast(),
        );
        player.write_all(&string("id", "waystones:warp_stone")).unwrap();
        player.finish().unwrap();
        // Left behind by Minecraft.
        std::fs::write(world.join("region/r.1.0.mca"), []).unwrap();
    }

    #[test]
    fn finds_mods_and_unvisited_chunks() {
        let world = TempDir::new(line!());
        make_world(world.path());
        let scan = scan(world.path(), &|| false).unwrap();
        assert_eq!((scan.chunks, scan.unvisited), (5, 3));
        assert_eq!(scan.unvisited_size, 4 * SECTOR as u64);
        assert_eq!(
            scan.namespaces.into_iter().collect::<Vec<_>>(),
            ["alexsmobs", "create", "farmersdelight", "waystones"]
        );
        assert!(super::scan(world.path(), &|| true).is_err());
    }

    #[test]
    fn trims_only_unvisited_chunks() {
        let world = TempDir::new(line!());
        make_world(world.path());
        let before = read(&world.path().join("region/r.0.0.mca"));
        trim(world.path()).unwrap();
        assert_eq!(read(&world.path().join("region/r.0.0.mca")), [before[0].clone(), before[2].clone()]);
        assert_eq!(read(&world.path().join("entities/r.0.0.mca")), [(0, string("id", "minecraft:cow"))]);
        assert!(!world.path().join("DIM-1/region/r.-1.0.mca").exists());
        assert!(world.path().join("region/r.1.0.mca").exists());
        let times = std::fs::read(world.path().join("region/r.0.0.mca")).unwrap();
        assert_eq!(read_u32(&times, SECTOR + 1023 * 4), Some(1023));
        let scan = scan(world.path(), &|| false).unwrap();
        assert_eq!((scan.chunks, scan.unvisited), (2, 0));
    }

    #[test]
    fn keeps_what_it_cannot_read() {
        let world = TempDir::new(line!());
        std::fs::create_dir_all(world.path().join("region")).unwrap();
        let path = world.path().join("region/r.0.0.mca");
        let mut damaged = region(&[
            (0, chunk("minecraft:stone", 0, 10)),
            (1, chunk("minecraft:stone", 0, 10)),
            (2, b"no time".to_vec()),
        ]);
        // One is in a format this doesn't know.
        let start = (read_u32(&damaged, 4).unwrap() >> 8) * SECTOR;
        damaged[start + 4] = 4;
        std::fs::write(&path, &damaged).unwrap();
        trim(world.path()).unwrap();
        let region = std::fs::read(&path).unwrap();
        assert_eq!(
            (0..CHUNKS)
                .filter(|index| sectors(&region, *index).unwrap().is_some())
                .collect::<Vec<_>>(),
            [1, 2]
        );
        // One points outside the file.
        damaged[8..12].copy_from_slice(&[0xff; 4]);
        std::fs::write(&path, &damaged).unwrap();
        trim(world.path()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
    }

    #[test]
    fn keeps_what_players_left_behind() {
        let world = TempDir::new(line!());
        for folder in ["region", "entities"] {
            std::fs::create_dir_all(world.path().join(folder)).unwrap();
        }
        let with = |extra: &[u8]| [chunk("minecraft:stone", 40, 10), extra.to_vec()].concat();
        let items = |count: u8| [&b"\x09\x00\x05Items\x0a\0\0\0"[..], &[count]].concat();
        std::fs::write(
            world.path().join("region/r.0.0.mca"),
            region(&[
                // Next to a visited chunk in the other region file, and too far away from it.
                (0, with(b"")),
                (3, with(b"")),
                // A chest with something in it, and an empty one.
                (320 + 10, with(&items(1))),
                (320 + 20, with(&items(0))),
                // A sign and a dog, and a cow.
                (640 + 10, with(&string("id", "minecraft:sign"))),
                (640 + 20, with(b"")),
                (640 + 30, with(b"")),
            ]),
        )
        .unwrap();
        std::fs::write(world.path().join("region/r.-1.0.mca"), region(&[(30, chunk("minecraft:stone", 100, 10))]))
            .unwrap();
        std::fs::write(
            world.path().join("entities/r.0.0.mca"),
            region(&[
                (640 + 20, b"\x0b\x00\x05Owner\0\0\0\x04".to_vec()),
                (640 + 30, string("id", "minecraft:cow")),
            ]),
        )
        .unwrap();
        assert_eq!(scan(world.path(), &|| false).unwrap().unvisited, 3);
        trim(world.path()).unwrap();
        let left: Vec<usize> =
            read(&world.path().join("region/r.0.0.mca")).into_iter().map(|(index, _)| index).collect();
        assert_eq!(left, [0, 330, 650, 660]);
        assert_eq!(read(&world.path().join("region/r.-1.0.mca")).len(), 1);
    }
}
