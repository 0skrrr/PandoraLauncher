use std::{fmt::Write, path::Path, process::Command};

fn main() {
    if let Ok(output) = Command::new("git").args(["rev-parse", "HEAD"]).output() {
        let mut git_hash = String::from_utf8(output.stdout).unwrap();
        git_hash.truncate(8);
        println!("cargo:rustc-env=GIT_REVISION={}", git_hash);
    }
    // Changes with every commit and checkout. Without it, the version shown in the settings stays an old one.
    if let Ok(output) = Command::new("git").args(["rev-parse", "--git-path", "logs/HEAD"]).output() {
        let log = String::from_utf8_lossy(&output.stdout);
        if Path::new(log.trim()).exists() {
            println!("cargo:rerun-if-changed={}", log.trim());
        }
    }

    generate_icons();
}

/// Writes the `PandoraIcon` enum, one variant per file in `assets/icons`.
/// Each icon also has a pixel drawing in `assets/icons-pixel` under the same name;
/// which one is drawn depends on the theme's `icon-set`.
fn generate_icons() {
    let icons = Path::new("../../assets/icons");
    let pixel_icons = Path::new("../../assets/icons-pixel");
    println!("cargo:rerun-if-changed={}", icons.display());
    println!("cargo:rerun-if-changed={}", pixel_icons.display());

    let mut names: Vec<String> = std::fs::read_dir(icons)
        .expect("assets/icons is missing")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".svg").map(str::to_string))
        .collect();
    names.sort_by_key(|name| pascal_case(name));

    let mut variants = String::new();
    let mut line_paths = String::new();
    let mut pixel_paths = String::new();
    let mut drawings = String::new();
    for name in &names {
        let variant = pascal_case(name);
        writeln!(variants, "    {variant},").unwrap();
        writeln!(line_paths, "            Self::{variant} => \"icons/{name}.svg\",").unwrap();
        let pixel = if pixel_icons.join(format!("{name}.svg")).exists() {
            format!("icons-pixel/{name}.svg")
        } else {
            format!("icons/{name}.svg")
        };
        writeln!(drawings, "        \"icons/{name}.svg\" => Some(\"{pixel}\"),").unwrap();
        writeln!(pixel_paths, "            Self::{variant} => \"{pixel}\",").unwrap();
    }

    let code = format!(
        "#[derive(IntoElement, Clone, Copy, Debug, PartialEq, Eq)]\n\
         pub enum PandoraIcon {{\n{variants}}}\n\n\
         impl PandoraIcon {{\n\
         \x20   /// Path of the line drawing.\n\
         \x20   pub fn line_path(self) -> &'static str {{\n\
         \x20       match self {{\n{line_paths}        }}\n    }}\n\n\
         \x20   /// Path of the pixel drawing, or the line drawing when there's no pixel one.\n\
         \x20   pub fn pixel_path(self) -> &'static str {{\n\
         \x20       match self {{\n{pixel_paths}        }}\n    }}\n}}\n\n\
         /// The pixel drawing that goes with the path of a line drawing.\n\
         fn pixel_drawing(path: &str) -> Option<&'static str> {{\n\
         \x20   match path {{\n{drawings}        _ => None,\n    }}\n}}\n"
    );
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("icons.rs");
    std::fs::write(out, code).unwrap();
}

/// `arrow-left-right` -> `ArrowLeftRight`, the same names gpui-component's `icon_named!` gives.
fn pascal_case(name: &str) -> String {
    name.split(['-', '_', '.'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) if first.is_ascii_digit() => part.to_string(),
                Some(first) => first.to_ascii_uppercase().to_string() + &chars.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect()
}
