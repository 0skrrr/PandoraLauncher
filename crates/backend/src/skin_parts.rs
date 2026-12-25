//! Skin parts, such as a hat, and the skins that the skin editor saves. Every part is a PNG file
//! with the size of a skin, named after the part. They are in the synced folder, next to the skin library.

use std::{io, path::Path, sync::Arc};

use bridge::skin_parts::{SkinPart, SkinPartChange};
use schema::unique_bytes::UniqueBytes;

use crate::{
    directories::LauncherDirectories,
    fs::{unique_name, write_safe},
    recently_deleted,
};

pub const FOLDER: &str = "skin_parts";

/// All parts, by name.
pub fn list(folder: &Path) -> Vec<SkinPart> {
    let mut parts: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let name = name.strip_suffix(".png")?;
            let png = std::fs::read(file.path()).ok()?;
            let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
            crate::skin_manager::SkinManager::is_valid_size(&image).then(|| SkinPart {
                name: name.into(),
                png: UniqueBytes::new(&png),
            })
        })
        .collect();
    parts.sort_by_cached_key(|part| (part.name.to_lowercase(), part.name.clone()));
    parts
}

pub fn change(directories: &LauncherDirectories, change: SkinPartChange) -> io::Result<()> {
    let folder = directories.own_synced_dir.join(FOLDER);
    match change {
        SkinPartChange::Add { name, png } => {
            std::fs::create_dir_all(&folder)?;
            write_safe(&folder.join(&*unique_name(&folder, &file_name(&name), false)), &png)
        },
        SkinPartChange::Rename { from, to } => {
            let (from, to) = (file_name(&from), file_name(&to));
            if from == to {
                return Ok(());
            }
            // Only the case can be different, which is the same file on some computers.
            let to = if from.to_lowercase() == to.to_lowercase() {
                to
            } else {
                unique_name(&folder, &to, false).into_owned()
            };
            std::fs::rename(folder.join(from), folder.join(to))
        },
        SkinPartChange::Delete { name } => {
            let file = folder.join(file_name(&name));
            if file.exists() {
                recently_deleted::move_in(directories, &file).map(|_| ())
            } else {
                Ok(())
            }
        },
    }
}

/// Writes a skin to the library, over `replace` if the editor saved it before. Returns the name of its file.
pub fn save_skin(library: &Path, name: &str, png: &[u8], replace: Option<&str>) -> io::Result<Arc<str>> {
    std::fs::create_dir_all(library)?;
    let file = match replace {
        Some(file) if library.join(file).is_file() && crate::fs::is_single_component_path_str(file) => file.to_string(),
        _ => unique_name(library, &file_name(name), false).into_owned(),
    };
    write_safe(&library.join(&file), png)?;
    Ok(file.into())
}

fn file_name(name: &str) -> String {
    let options = sanitize_filename::Options {
        windows: true,
        ..Default::default()
    };
    let name = sanitize_filename::sanitize_with_options(name.trim(), options);
    // Files that start with a dot are hidden.
    let name = name.trim_start_matches('.').trim();
    format!("{}.png", if name.is_empty() { "skin" } else { name })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_scan::tests::TempDir;

    fn png(shade: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(64, 64, image::Rgba([shade, 0, 0, 255]))
            .write_to(&mut io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn parts_are_added_renamed_and_deleted() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().into());
        let folder = directories.own_synced_dir.join(FOLDER);
        let names = || list(&folder).into_iter().map(|part| part.name.to_string()).collect::<Vec<_>>();
        assert!(names().is_empty());
        for name in ["Hat", "Hat", "../a/b", " beard "] {
            change(
                &directories,
                SkinPartChange::Add {
                    name: name.into(),
                    png: png(1).into(),
                },
            )
            .unwrap();
        }
        std::fs::write(folder.join("notes.txt"), b"text").unwrap();
        std::fs::write(folder.join("broken.png"), b"text").unwrap();
        assert_eq!(names(), ["ab", "beard", "Hat", "Hat (1)"]);

        change(
            &directories,
            SkinPartChange::Rename {
                from: "ab".into(),
                to: "Hat".into(),
            },
        )
        .unwrap();
        change(
            &directories,
            SkinPartChange::Rename {
                from: "beard".into(),
                to: "Beard".into(),
            },
        )
        .unwrap();
        change(
            &directories,
            SkinPartChange::Rename {
                from: "Beard".into(),
                to: "Beard".into(),
            },
        )
        .unwrap();
        assert_eq!(names(), ["Beard", "Hat", "Hat (1)", "Hat (2)"]);

        change(&directories, SkinPartChange::Delete { name: "Hat".into() }).unwrap();
        change(&directories, SkinPartChange::Delete { name: "Hat".into() }).unwrap();
        assert_eq!(names(), ["Beard", "Hat (1)", "Hat (2)"]);
        assert_eq!(std::fs::read_dir(recently_deleted::folder(&directories)).unwrap().count(), 1);
    }

    #[test]
    fn a_saved_skin_only_replaces_its_own_file() {
        let temp = TempDir::new(line!());
        let library = temp.path().join("skins");
        assert_eq!(&*save_skin(&library, "me", &png(1), None).unwrap(), "me.png");
        let file = save_skin(&library, "me", &png(2), None).unwrap();
        assert_eq!(&*file, "me (1).png");
        assert_eq!(save_skin(&library, "me", &png(3), Some(&file)).unwrap(), file);
        assert_eq!(std::fs::read(library.join("me.png")).unwrap(), png(1));
        assert_eq!(std::fs::read(library.join(&*file)).unwrap(), png(3));
        // If it was deleted in the meantime it's a new one.
        std::fs::remove_file(library.join(&*file)).unwrap();
        assert_eq!(&*save_skin(&library, "Other", &png(3), Some(&file)).unwrap(), "Other.png");
    }
}
