use anyhow::{Result, anyhow};
use indexmap::IndexMap;
use lapce_core::mode::Modes;
use tracing::{debug, error};

use super::keymap::{KeyMap, KeyMapPress};

pub struct KeyMapLoader {
    keymaps: IndexMap<Vec<KeyMapPress>, Vec<KeyMap>>,
    command_keymaps: IndexMap<String, Vec<KeyMap>>,
}

impl KeyMapLoader {
    pub fn new() -> Self {
        Self {
            keymaps: Default::default(),
            command_keymaps: Default::default(),
        }
    }

    pub fn load_from_str<'a>(
        &'a mut self,
        s: &str,
        modal: bool,
    ) -> Result<&'a mut Self> {
        let toml_keymaps: toml_edit::Document = s.parse()?;
        let toml_keymaps = match toml_keymaps.get("keymaps") {
            // An empty or comment-only file has nothing to load. That is
            // not a problem worth a warning on every reload.
            None => return Ok(self),
            Some(item) => item.as_array_of_tables().ok_or_else(|| {
                anyhow!("`keymaps` must be an array of tables ([[keymaps]])")
            })?,
        };

        let mut ignored_modal = 0usize;
        for toml_keymap in toml_keymaps {
            let keymap = match Self::get_keymap(toml_keymap, modal) {
                Ok(Some(keymap)) => keymap,
                Ok(None) => {
                    // Modal-only keymap while modal editing is off.
                    ignored_modal += 1;
                    continue;
                }
                Err(err) => {
                    error!("Could not parse keymap: {err}");
                    continue;
                }
            };

            let (command, bind) = match keymap.command.strip_prefix('-') {
                Some(cmd) => (cmd.to_string(), false),
                None => (keymap.command.clone(), true),
            };

            let current_keymaps = self.command_keymaps.entry(command).or_default();
            if bind {
                current_keymaps.push(keymap.clone());
                for i in 1..keymap.key.len() + 1 {
                    let key = keymap.key[..i].to_vec();
                    self.keymaps.entry(key).or_default().push(keymap.clone());
                }
            } else {
                let is_keymap = |k: &KeyMap| -> bool {
                    k.when == keymap.when
                        && k.modes == keymap.modes
                        && k.key == keymap.key
                };
                if let Some(index) = current_keymaps.iter().position(is_keymap) {
                    current_keymaps.remove(index);
                }
                for i in 1..keymap.key.len() + 1 {
                    if let Some(keymaps) = self.keymaps.get_mut(&keymap.key[..i]) {
                        if let Some(index) = keymaps.iter().position(is_keymap) {
                            keymaps.remove(index);
                        }
                    }
                }
            }
        }

        if ignored_modal > 0 {
            debug!(
                "{ignored_modal} modal-only keymaps not loaded (modal editing is off)"
            );
        }

        Ok(self)
    }

    #[allow(clippy::type_complexity)]
    pub fn finalize(
        self,
    ) -> (
        IndexMap<Vec<KeyMapPress>, Vec<KeyMap>>,
        IndexMap<String, Vec<KeyMap>>,
    ) {
        let Self {
            keymaps: map,
            command_keymaps: command_map,
        } = self;

        (map, command_map)
    }

    fn get_keymap(
        toml_keymap: &toml_edit::Table,
        modal: bool,
    ) -> Result<Option<KeyMap>> {
        let key = toml_keymap
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("no key in keymap"))?;

        let modes = get_modes(toml_keymap);
        // If not using modal editing, remove keymaps that only make sense in modal.
        if !modal
            && !modes.is_empty()
            && !modes.contains(Modes::INSERT)
            && !modes.contains(Modes::TERMINAL)
        {
            return Ok(None);
        }

        let presses = KeyMapPress::parse(key);
        // `parse` drops presses it cannot read. Binding the shortened
        // sequence (for example `g` instead of `g <bad>`) would silently
        // hijack a different key, so reject the whole keymap instead.
        if presses.is_empty()
            || presses.len() != key.split(' ').filter(|k| !k.is_empty()).count()
        {
            return Err(anyhow!("unrecognized key in {key:?}"));
        }

        Ok(Some(KeyMap {
            key: presses,
            modes,
            when: toml_keymap
                .get("when")
                .and_then(|w| w.as_str())
                .map(|w| w.to_string()),
            command: toml_keymap
                .get("command")
                .and_then(|c| c.as_str())
                .map(|w| w.trim().to_string())
                .unwrap_or_default(),
        }))
    }
}

fn get_modes(toml_keymap: &toml_edit::Table) -> Modes {
    toml_keymap
        .get("mode")
        .and_then(|v| v.as_str())
        .map(Modes::parse)
        .unwrap_or_else(Modes::empty)
}

#[cfg(test)]
mod robustness_tests {
    use super::*;

    #[test]
    fn missing_keymaps_table_is_ok_and_empty() {
        for s in ["", "# only a comment\n", "[other]\nx = 1\n"] {
            let mut l = KeyMapLoader::new();
            assert!(l.load_from_str(s, false).is_ok(), "{s:?}");
            let (m, c) = l.finalize();
            assert!(m.is_empty() && c.is_empty());
        }
    }

    #[test]
    fn wrong_shape_and_invalid_toml_are_errors_not_panics() {
        let mut l = KeyMapLoader::new();
        assert!(l.load_from_str("keymaps = 3\n", false).is_err());
        assert!(l.load_from_str("[[keymaps]\n", false).is_err());
    }

    #[test]
    fn modal_keymaps_are_skipped_when_not_modal_and_kept_when_modal() {
        let s = "[[keymaps]]\nkey = \"j\"\ncommand = \"down\"\nmode = \"n\"\n";
        let mut l = KeyMapLoader::new();
        l.load_from_str(s, false).unwrap();
        assert!(l.finalize().0.is_empty());
        let mut l = KeyMapLoader::new();
        l.load_from_str(s, true).unwrap();
        assert_eq!(l.finalize().0.len(), 1);
    }

    #[test]
    fn keymap_with_unrecognized_press_is_dropped_whole() {
        let s = "[[keymaps]]\nkey = \"g [nosuchkey]\"\ncommand = \"x\"\n\n[[keymaps]]\nkey = \"ctrl+w\"\ncommand = \"y\"\n";
        let mut l = KeyMapLoader::new();
        l.load_from_str(s, true).unwrap();
        let (_, c) = l.finalize();
        assert!(!c.contains_key("x"), "must not bind the truncated `g`");
        assert!(c.contains_key("y"));
    }

    #[test]
    fn missing_key_or_empty_key_is_skipped() {
        let s = "[[keymaps]]\ncommand = \"x\"\n\n[[keymaps]]\nkey = \"\"\ncommand = \"z\"\n";
        let mut l = KeyMapLoader::new();
        assert!(l.load_from_str(s, true).is_ok());
        assert!(l.finalize().1.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use floem::keyboard::Key;

    use super::*;
    use crate::keypress::keymap::KeyMapKey;

    #[test]
    fn test_keymap() {
        let keymaps = r#"
[[keymaps]]
key = "ctrl+w l l"
command = "right"
when = "n"

[[keymaps]]
key = "ctrl+w l"
command = "right"
when = "n"

[[keymaps]]
key = "ctrl+w h"
command = "left"
when = "n"

[[keymaps]]
key = "ctrl+w"
command = "left"
when = "n"

[[keymaps]]
key = "End"
command = "line_end"
when = "n"

[[keymaps]]
key = "shift+i"
command = "insert_first_non_blank"
when = "n"
        
[[keymaps]]
key = "MouseForward"
command = "jump_location_forward"

[[keymaps]]
key = "MouseBackward"
command = "jump_location_backward"
        
[[keymaps]]
key = "Ctrl+MouseMiddle"
command = "goto_definition"
        "#;
        let mut loader = KeyMapLoader::new();
        loader.load_from_str(keymaps, true).unwrap();

        let (keymaps, _) = loader.finalize();

        // Lower case modifiers
        let keypress = KeyMapPress::parse("ctrl+w");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 4);

        let keypress = KeyMapPress::parse("ctrl+w l");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 2);

        let keypress = KeyMapPress::parse("ctrl+w h");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("ctrl+w l l");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("end");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        // Upper case modifiers
        let keypress = KeyMapPress::parse("Ctrl+w");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 4);

        let keypress = KeyMapPress::parse("Ctrl+w l");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 2);

        let keypress = KeyMapPress::parse("Ctrl+w h");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("Ctrl+w l l");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("End");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        // No modifier
        let keypress = KeyMapPress::parse("shift+i");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        // Mouse keys
        let keypress = KeyMapPress::parse("MouseForward");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("mousebackward");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("Ctrl+MouseMiddle");
        assert_eq!(keymaps.get(&keypress).unwrap().len(), 1);

        let keypress = KeyMapPress::parse("Ctrl++");
        assert_eq!(
            keypress[0].key,
            KeyMapKey::Logical(Key::Character("+".into()))
        );

        let keypress = KeyMapPress::parse("+");
        assert_eq!(
            keypress[0].key,
            KeyMapKey::Logical(Key::Character("+".into()))
        );
    }
}

#[cfg(test)]
mod mouse_navigation_defaults_tests {
    use super::*;
    #[test]
    fn mouse_navigation_defaults_work_in_modal_and_nonmodal_and_can_be_unbound() {
        for modal in [false, true] {
            let mut loader = KeyMapLoader::new();
            loader.load_from_str(include_str!("../../../defaults/keymaps-common.toml"), modal).unwrap();
            let (keys, _) = loader.finalize();
            for (name, command) in [("MouseBackward", "jump_location_backward"), ("MouseForward", "jump_location_forward")] {
                let matches = &keys[&KeyMapPress::parse(name)];
                assert!(matches.iter().any(|k| k.command == command && k.modes.is_empty() && k.when.is_none()));
            }
            let mut loader = KeyMapLoader::new();
            loader.load_from_str(include_str!("../../../defaults/keymaps-common.toml"), modal).unwrap();
            loader.load_from_str("[[keymaps]]\nkey = \"MouseBackward\"\ncommand = \"-jump_location_backward\"\n", modal).unwrap();
            let (keys, _) = loader.finalize();
            assert!(keys.get(&KeyMapPress::parse("MouseBackward")).map(|v| v.iter().all(|k| k.command != "jump_location_backward")).unwrap_or(true));
        }
    }
}
