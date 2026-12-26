//! `redex --play`: a launcher's Play starts the game itself, without the start screen. What was played last is kept in
//! `<data>/last-played.json` (written only for `--play`): the character and the way to play. A first Play, with nothing on
//! this PC yet, starts the game offline without a character: the game asks for the trainer itself, and once it has
//! saved, that trainer joins the character list at the next Play.
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::characters::{now_ms, Store};
use super::{storage, Launch, Mode, Play, Start};
use redex_proto::{TITLE_X, TITLE_Y};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Way {
    Offline,
    P2p,
    Online,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Last {
    /// 16 hex digits, as characters.json writes it
    character: String,
    mode: Way,
}

fn load(data: &Path) -> Option<(u64, Play)> {
    let last: Last = serde_json::from_str(&std::fs::read_to_string(data.join("last-played.json")).ok()?).ok()?;
    let play = match last.mode {
        Way::Offline => Play::Offline,
        Way::P2p => Play::P2p,
        Way::Online => Play::Online,
    };
    Some((u64::from_str_radix(&last.character, 16).ok()?, play))
}

/// Keeps what was started for the next `--play`. A room code is not kept (it is one evening's lobby), only that it was P2P.
pub fn keep(data: &Path, launch: &Launch) {
    let Some(id) = launch.character else { return };
    let mode = match launch.mode {
        Mode::Offline => Way::Offline,
        Mode::P2p { .. } | Mode::Lobby(_) => Way::P2p,
        Mode::Online { .. } => Way::Online,
    };
    let text = serde_json::to_string_pretty(&Last { character: format!("{id:016x}"), mode }).unwrap_or_default();
    // whole or not at all
    let (tmp, file) = (data.join("last-played.json.new"), data.join("last-played.json"));
    if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &file)) {
        log::warn!("could not keep what was played last: {e}");
    }
}

impl Start {
    /// What `--play` starts for this dump, None when the start screen has to ask: the game is not built, the last
    /// character is gone, an online one can't sign in just now, or there are several characters and none was played yet.
    pub(super) fn again(&mut self, dump: &Path) -> Option<Launch> {
        self.selected = self.library.games.iter().position(|g| g.dump == dump)?;
        if !self.ready() || self.storage.blocks_play().is_some() {
            return None;
        }
        if let Some((id, play)) = load(&self.data) {
            if play == Play::Online {
                self.session.check();
                self.session.wait();
            }
            self.character = Some(id);
            return self.playable(play);
        }
        let new = !self.data.join("characters.json").exists() && !self.data.join("characters").exists();
        if new && xr_net::account::saved_session(&self.data, &self.session.servers.accounts).is_none() && !self.adopt() {
            let game = &self.library.games[self.selected];
            return Some(Launch { dump: game.dump.clone(), build_dir: self.data.join("build").join(&game.build_id), mode: Mode::Offline, character: None });
        }
        let [only] = &self.store.characters[..] else { return None };
        self.character = Some(only.id);
        self.playable(Play::Offline)
    }

    /// The trainer of a first game played without a character joins the list, with a copy of its save ("Import a
    /// save"). False when there is no such save yet, or it can't be taken now: the game goes on with it as it is.
    fn adopt(&mut self) -> bool {
        let saves = [TITLE_X, TITLE_Y].map(|t| self.data.join(format!("user/savedata/{t:016X}/main")));
        // the game writes a save without a name before it asks for one
        let named = |main: &&std::path::PathBuf| std::fs::read(main).is_ok_and(|b| xr_net::x::trainer_name(&b).is_some());
        let Some(main) = saves.iter().find(named).filter(|_| storage::saves_free(&self.data)) else { return false };
        let mut store = Store::default();
        let added = store.import(&self.data, main, now_ms()).and_then(|_| store.save(&self.data)).inspect_err(|_| {
            // this folder was made just now, for the copy only (`again` adopts only while there is none)
            let _ = std::fs::remove_dir_all(self.data.join("characters"));
        });
        match added {
            Ok(()) => self.store = store,
            Err(e) => log::warn!("the first game's trainer could not join the characters: {e}"),
        }
        !self.store.characters.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{account, Settings};
    use super::*;
    use xr_net::x::look::Look;

    /// a built X in a data folder of its own, and no character
    fn built(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let data = account::testing::temp(name);
        let (build, dump) = (data.join("build/x-usa-v0.2.0"), data.join("x.cci"));
        std::fs::create_dir_all(&build).unwrap();
        for f in [build.join("xgame.dll"), build.join("verified.txt"), dump.clone()] {
            std::fs::write(f, b"").unwrap();
        }
        let library = serde_json::json!({ "games": [{ "build_id": "x-usa-v0.2.0", "dump": dump }] });
        std::fs::write(data.join("library.json"), library.to_string()).unwrap();
        (data, dump)
    }

    fn again(data: &Path, dump: &Path) -> Option<Launch> {
        Start::new(data.to_path_buf(), Err("a test".into()), Settings::default()).again(dump)
    }

    fn add(data: &Path, name: &str) -> u64 {
        let mut store = Store::load(data);
        let id = store.create(name, Look::default_for(1).appearance().unwrap(), 1).unwrap();
        store.save(data).unwrap();
        id
    }

    #[test]
    fn play_starts_the_last_character_the_last_way() {
        let (data, dump) = built("last");
        let one = add(&data, "One");
        // never played: the only character, offline
        let first = again(&data, &dump).unwrap();
        assert_eq!((first.character, &first.mode), (Some(one), &Mode::Offline));
        // two and none played yet: the player says which
        let two = add(&data, "Two");
        assert_eq!(again(&data, &dump), None);
        for (mode, next) in [(Mode::P2p { world: None }, Mode::P2p { world: None }), (Mode::Lobby("K7MQ2X".into()), Mode::P2p { world: None }), (Mode::Offline, Mode::Offline)] {
            keep(&data, &Launch { character: Some(two), mode, ..first.clone() });
            assert_eq!(again(&data, &dump), Some(Launch { character: Some(two), mode: next, ..first.clone() }));
        }
        // an online character with no session on this PC, a removed one, another file, no build: the start screen
        keep(&data, &Launch { character: Some(two), mode: Mode::Online { world: "w".into(), account: "a".into() }, ..first.clone() });
        assert_eq!(load(&data), Some((two, Play::Online)));
        let mut app = Start::new(data.clone(), Err("a test".into()), Settings::default());
        app.session = account::Session::idle(data.clone(), account::Servers { accounts: "http://127.0.0.1:9".into(), world: "tls:127.0.0.1:9".into() });
        assert_eq!(app.again(&dump), None);
        keep(&data, &Launch { character: Some(7), ..first.clone() });
        assert_eq!(again(&data, &dump), None);
        keep(&data, &first);
        assert_eq!(again(&data, &data.join("y.cci")), None);
        std::fs::remove_file(data.join("build/x-usa-v0.2.0/verified.txt")).unwrap();
        assert_eq!(again(&data, &dump), None);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_first_play_lets_the_game_ask_and_its_trainer_joins_the_list() {
        let (data, dump) = built("first");
        let asks = |l: Option<Launch>| l.is_some_and(|l| l.mode == Mode::Offline && l.character.is_none() && !l.args().iter().any(|a| a == "--character"));
        assert!(asks(again(&data, &dump)));
        // closed before the game knew a name: it asks again
        let main = data.join("user/savedata/0004000000055D00/main");
        std::fs::create_dir_all(main.parent().unwrap()).unwrap();
        let mut save = vec![0u8; 0x65600];
        std::fs::write(&main, &save).unwrap();
        assert!(asks(again(&data, &dump)));
        assert!(!data.join("characters").exists() && !data.join("characters.json").exists());
        // saved: the trainer is a character now, with the save, and is played
        let look = Look::default_for(1).appearance().unwrap();
        save[0x14005] = look.gender;
        save[0x14030..0x14040].copy_from_slice(&look.fashion);
        save[0x14048..0x1404C].copy_from_slice(&[b'M', 0, b'o', 0]);
        std::fs::write(&main, &save).unwrap();
        // a copy that fails (a file beside it is held open) leaves nothing behind: the game goes on, and it is tried again
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let held = std::fs::OpenOptions::new().write(true).create(true).share_mode(0).open(main.with_file_name("other")).unwrap();
            assert!(asks(again(&data, &dump)));
            assert!(!data.join("characters").exists() && !data.join("characters.json").exists());
            drop(held);
        }
        let id = again(&data, &dump).unwrap().character.expect("no character");
        let store = Store::load(&data);
        assert_eq!(store.characters.iter().map(|c| (c.id, &*c.name)).collect::<Vec<_>>(), [(id, "Mo")]);
        let copy = super::super::characters::user_dir(&data, id).join("savedata/0004000000055D00/main");
        assert_eq!(std::fs::read(copy).unwrap(), save);
        // once only
        assert_eq!(again(&data, &dump).unwrap().character, Some(id));
        // every character removed: the start screen, never the old save by itself
        let mut store = Store::load(&data);
        store.remove(id);
        store.save(&data).unwrap();
        assert_eq!(again(&data, &dump), None);
        let _ = std::fs::remove_dir_all(data);
    }
}
