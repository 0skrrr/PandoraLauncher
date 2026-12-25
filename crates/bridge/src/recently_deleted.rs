//! Names in the Recently deleted folder, shared by the backend (which moves things there)
//! and the frontend (which lists them).
//!
//! Each entry is named `<date> <time> <original name>`, such as `2026-12-21 16.05.12 Survival`,
//! so the folder sorts by date and stays readable when opened by hand.

/// Folder inside the launcher folder that holds deleted instances.
pub const FOLDER: &str = "recently_deleted";

/// chrono format of the date at the start of each entry's name.
pub const DATE_FORMAT: &str = "%Y-%m-%d %H.%M.%S";

/// Days an entry is kept before it is removed for good.
pub const KEEP_DAYS: i64 = 30;

const DATE_LEN: usize = "2026-12-21 16.05.12".len();

/// Splits an entry name into its date text and original name.
pub fn split_entry_name(entry: &str) -> Option<(&str, &str)> {
    if entry.len() <= DATE_LEN + 1 || !entry.is_char_boundary(DATE_LEN) || entry.as_bytes()[DATE_LEN] != b' ' {
        return None;
    }
    let (date, rest) = entry.split_at(DATE_LEN);
    let name = &rest[1..];
    (!name.is_empty()).then_some((date, name))
}

#[cfg(test)]
mod tests {
    use super::split_entry_name;

    #[test]
    fn splits_date_and_name() {
        assert_eq!(
            split_entry_name("2026-12-21 16.05.12 Survival 1.21"),
            Some(("2026-12-21 16.05.12", "Survival 1.21"))
        );
        assert_eq!(split_entry_name("Survival"), None);
        assert_eq!(split_entry_name("2026-12-21 16.05.12 "), None);
        assert_eq!(split_entry_name("2026-12-21 16.05.12x Survival"), None);
    }
}
