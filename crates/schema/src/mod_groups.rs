use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Mods that can be turned on and off together. A mod is in one group at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModGroup {
    pub name: String,
    /// See [`mod_key`].
    pub mods: BTreeSet<String>,
}

/// What a group remembers a mod by: its id, which stays the same in other versions, or else its file name.
pub fn mod_key(id: Option<&str>, filename: &str) -> String {
    id.unwrap_or(filename.trim_end_matches(".disabled")).to_string()
}

/// Moves mods into the group called `to`, which is made if it doesn't exist, or out of their
/// groups if `to` is `None`. Groups that this leaves empty are removed.
pub fn move_mods(groups: &mut Vec<ModGroup>, mods: BTreeSet<String>, to: Option<&str>) {
    groups.retain_mut(|group| {
        let had_mods = !group.mods.is_empty();
        group.mods.retain(|name| !mods.contains(name));
        !had_mods || !group.mods.is_empty() || Some(&*group.name) == to
    });
    let Some(to) = to else {
        return;
    };
    match groups.iter_mut().find(|group| group.name == to) {
        Some(group) => group.mods.extend(mods),
        None => groups.push(ModGroup {
            name: to.to_string(),
            mods,
        }),
    }
}

/// Renames a group. If the new name is taken, the two become one.
pub fn rename(groups: &mut Vec<ModGroup>, from: &str, to: &str) {
    if from == to {
        return;
    }
    if groups.iter().any(|group| group.name == to) {
        if let Some(index) = groups.iter().position(|group| group.name == from) {
            let mods = groups[index].mods.clone();
            move_mods(groups, mods, Some(to));
            groups.retain(|group| group.name != from);
        }
    } else if let Some(group) = groups.iter_mut().find(|group| group.name == from) {
        group.name = to.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(mods: &[&str]) -> BTreeSet<String> {
        mods.iter().map(|name| name.to_string()).collect()
    }

    fn show(groups: &[ModGroup]) -> Vec<String> {
        groups
            .iter()
            .map(|group| format!("{}: {}", group.name, group.mods.iter().cloned().collect::<Vec<_>>().join(" ")))
            .collect()
    }

    #[test]
    fn a_mod_is_in_one_group() {
        let mut groups = Vec::new();
        move_mods(&mut groups, set(&["sodium", "lithium", "iris"]), Some("Performance"));
        move_mods(&mut groups, set(&["iris"]), Some("Looks"));
        assert_eq!(show(&groups), ["Performance: lithium sodium", "Looks: iris"]);
        move_mods(&mut groups, set(&["iris", "sodium"]), None);
        assert_eq!(show(&groups), ["Performance: lithium"]);
        // Moving a mod into the group it's in already keeps the group.
        move_mods(&mut groups, set(&["lithium"]), Some("Performance"));
        assert_eq!(show(&groups), ["Performance: lithium"]);
    }

    #[test]
    fn renaming_to_a_taken_name_joins_groups() {
        let mut groups = Vec::new();
        move_mods(&mut groups, set(&["a"]), Some("A"));
        move_mods(&mut groups, set(&["b"]), Some("B"));
        rename(&mut groups, "A", "C");
        assert_eq!(show(&groups), ["C: a", "B: b"]);
        rename(&mut groups, "C", "B");
        assert_eq!(show(&groups), ["B: a b"]);
    }

    #[test]
    fn keys_survive_updates_and_turning_off() {
        assert_eq!(mod_key(Some("sodium"), "sodium-0.6.jar"), "sodium");
        assert_eq!(mod_key(None, "odd.jar.disabled"), "odd.jar");
    }
}
