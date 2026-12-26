//! What a game launcher starts RE:DEX with (see recomplauncher.json):
//! - `redex --game <dump>`: the start screen with that game chosen, added first when the list doesn't have it;
//! - `redex --play --game <dump>`: that game itself, as it was played last (xr-frontend's `start/last.rs`); the start screen
//!   only when something is missing;
//! - `redex --prepare --game <dump>...`: builds the game without a window, as "Add your game" does, printing
//!   `progress <0-1> <text>` lines. A game already built by this release is done at once. Exits 0 when all are ready,
//!   1 with the reason on the last line.
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use redex_builder::{BuildJob, Event, Seams, Stage, Toolchain};
use xr_frontend::start::library::Library;
use xr_frontend::start::{game_name, stage_name};

#[derive(Debug, PartialEq)]
pub enum Ask {
    Start(PathBuf),
    Play(PathBuf),
    Prepare(Vec<PathBuf>),
}

/// what the command line asks for, None when it is not one of ours (the game's own flags)
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Ask>, String> {
    let mut args = args.into_iter().peekable();
    if !args.peek().and_then(|a| a.to_str()).is_some_and(|a| ["--prepare", "--play", "--game"].contains(&a) || a.starts_with("--game=")) {
        return Ok(None);
    }
    let (mut prepare, mut play, mut games) = (false, false, Vec::new());
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--prepare") => prepare = true,
            Some("--play") => play = true,
            Some("--game") => games.push(PathBuf::from(args.next().ok_or("--game needs a file")?)),
            Some(s) if s.starts_with("--game=") => games.push(PathBuf::from(&s["--game=".len()..])),
            _ => return Err(format!("unknown argument {a:?} with --game, --play or --prepare (--help lists them)")),
        }
    }
    if prepare && play {
        return Err("--prepare only builds: it goes without --play".into());
    }
    match (prepare, games.len()) {
        (true, 0) => Err("Choose your Pokémon X or Pokémon Y game file.".into()),
        (true, _) => Ok(Some(Ask::Prepare(games))),
        (false, 1) => Ok(games.pop().map(|game| if play { Ask::Play(game) } else { Ask::Start(game) })),
        _ => Err("--play and the start screen take one --game".into()),
    }
}

fn progress(done: f32, text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "progress {done:.3} {text}").and_then(|()| out.flush());
}

/// where a stage starts and how much of the build it is
fn share(stage: Stage) -> (f32, f32) {
    match stage {
        Stage::Check => (0.0, 0.05),
        Stage::Unpack => (0.05, 0.05),
        Stage::Recompile => (0.1, 0.1),
        Stage::Build => (0.2, 0.7),
        Stage::Verify => (0.9, 0.1),
    }
}

/// the setup input (recomplauncher.json's `inputs`) a dump belongs to, by the title it says it is
fn input_id(dump: &Path) -> Option<&'static str> {
    let title = xr_intake::cartridge_title(dump)?;
    xr_intake::KNOWN.iter().find(|k| k.title_id == title).map(|k| &k.id[..1])
}

/// `seams` are the builder's own steps (a test has no real dump)
pub fn prepare(data: &Path, tools: Toolchain, games: Vec<PathBuf>, seams: Seams) -> Result<(), String> {
    let mut library = Library::load(data);
    // the player waits for this, and the builder's tools run at idle priority: every core, as "Build faster" does
    let jobs = std::thread::available_parallelism().map_or(2, |n| n.get() as u32);
    let mut built = false;
    for (i, dump) in games.iter().enumerate() {
        let at = |f: f32| (i as f32 + f) / games.len() as f32;
        let (mut stage, mut name) = (Stage::Check, None);
        let mut result = Err("The build stopped before it was finished. Try again.".to_owned());
        let job = BuildJob::start_with(dump.clone(), data.to_path_buf(), tools.clone(), jobs, seams);
        for event in job.events().iter() {
            let say = |stage: Stage, part: f32, name: &Option<String>| {
                let (from, size) = share(stage);
                let name = name.as_ref().map_or_else(String::new, |n| format!("{n}: "));
                progress(at(from + size * part), &format!("{name}{}", stage_name(stage)));
            };
            match event {
                Event::Stage(s) => {
                    stage = s;
                    built |= s != Stage::Check;
                    say(s, 0.0, &name);
                }
                Event::Identified { build_id } => name = Some(game_name(build_id)),
                Event::Progress { done, total } => say(stage, done as f32 / total.max(1) as f32, &name),
                Event::Log(line) => log::info!("build: {line}"),
                Event::Done { build_id, .. } => result = Ok(build_id),
                Event::Failed { stage, message } => {
                    // the first line is the player's, the rest is for the log
                    log::warn!("build stopped at {stage:?}: {message}");
                    result = Err(message.lines().next().unwrap_or_default().to_owned());
                }
            }
        }
        match result {
            Ok(id) => {
                let _ = library.add_with(dump.clone(), |_| Ok(id.to_owned()));
                library.save(data).map_err(|e| format!("We couldn't save your games list: {e}"))?;
            }
            Err(why) => {
                // the file itself was refused: the launcher asks for that one again
                if let (None, Some(id)) = (&name, input_id(dump)) {
                    println!("wrong-input {id} {why}");
                }
                return Err(why);
            }
        }
    }
    progress(1.0, if built { "Ready to play" } else { "Already built" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(args: &[&str]) -> Result<Option<Ask>, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn only_a_launchers_arguments_are_taken() {
        // everything else stays with the game's own flags
        assert_eq!(ask(&[]), Ok(None));
        assert_eq!(ask(&["--help"]), Ok(None));
        assert_eq!(ask(&["--cci", "x.cci", "--build", "b"]), Ok(None));
        let dump = |s: &str| PathBuf::from(s);
        assert_eq!(ask(&["--game", "my games/x.cci"]), Ok(Some(Ask::Start(dump("my games/x.cci")))));
        assert_eq!(ask(&["--game=x=1.cci"]), Ok(Some(Ask::Start(dump("x=1.cci")))));
        assert_eq!(ask(&["--play", "--game=x.cci"]), Ok(Some(Ask::Play(dump("x.cci")))));
        assert_eq!(ask(&["--game=x.cci", "--play"]), Ok(Some(Ask::Play(dump("x.cci")))));
        assert!(ask(&["--play"]).is_err() && ask(&["--prepare", "--play", "--game=x.cci"]).is_err());
        assert_eq!(ask(&["--prepare", "--game=x.cci", "--game", "y.3ds"]), Ok(Some(Ask::Prepare(vec![dump("x.cci"), dump("y.3ds")]))));
        assert!(ask(&["--game"]).is_err() && ask(&["--game=x", "--game=y"]).is_err() && ask(&["--prepare", "--mute"]).is_err());
        assert_eq!(ask(&["--prepare"]), Err("Choose your Pokémon X or Pokémon Y game file.".into()));
    }

    #[test]
    fn prepare_leaves_a_ready_game_alone() {
        let data = std::env::temp_dir().join(format!("redex-prepare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let known = xr_intake::KNOWN[0];
        let build = data.join("build").join(known.id);
        std::fs::create_dir_all(&build).unwrap();
        let tools = Toolchain { bin: data.clone(), functions: data.clone(), recomp: data.join("xr-recomp.exe"), redex: data.join("redex.exe") };
        // no space, so a game that isn't ready stops before it builds
        let seams = Seams { identify: |_| Ok((xr_intake::KNOWN[0], "0".repeat(64))), free_bytes: |_| 0, ..Seams::default() };
        let dump = data.join("x.cci");
        std::fs::write(&dump, "").unwrap();
        // built by these tools: done, and in the library (a new release runs this again)
        std::fs::write(build.join("xgame.dll"), "").unwrap();
        std::fs::write(build.join("verified.txt"), format!("{}\n{}\n", known.id, tools.stamp())).unwrap();
        assert_eq!(prepare(&data, tools.clone(), vec![dump.clone()], seams), Ok(()));
        let library = Library::load(&data);
        assert_eq!(library.games.iter().map(|g| (&*g.build_id, &g.dump)).collect::<Vec<_>>(), [(known.id, &dump)]);
        // built by older tools: not taken as ready
        std::fs::write(build.join("verified.txt"), known.id).unwrap();
        assert!(prepare(&data, tools, vec![dump], seams).unwrap_err().contains("free disk space"));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_refused_dump_names_its_setup_input() {
        let file = std::env::temp_dir().join(format!("redex-input-id-{}", std::process::id()));
        let mut head = vec![0u8; 0x200];
        head[0x100..0x104].copy_from_slice(b"NCSD");
        for (title, id) in [(0x0004000000055D00u64, Some("x")), (0x0004000000055E00, Some("y")), (0x0004000000030100, None)] {
            head[0x108..0x110].copy_from_slice(&title.to_le_bytes());
            std::fs::write(&file, &head).unwrap();
            assert_eq!(input_id(&file), id);
        }
        std::fs::write(&file, b"not a cartridge").unwrap();
        assert_eq!(input_id(&file), None);
        let _ = std::fs::remove_file(file);
    }
}
