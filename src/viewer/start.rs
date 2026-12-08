//! Front end before a world exists: browsing and quitting cannot create a save.
use super::*;
use crate::menu::{Action, Menu, Page};

pub enum Start {
    Chapter,
    NewGame,
    Load(Box<save::Loaded>),
    Quit,
}

/// The front end, with its soundtrack. Every way out stops the track and frees its buffer
/// before returning, so no level load or film starts with it resident.
pub async fn choose(
    options: &mut Options,
    assets: &mut Assets,
    menu: &mut Menu,
    preferences: &mut crate::preferences::Preferences,
    input: &mut crate::input::Input,
    audio: &mut Audio,
    store: &Store,
    deletion_allowed: bool,
    maps: &[String],
) -> Start {
    let start = choose_inner(options, assets, menu, preferences, input, audio, store, deletion_allowed, maps).await;
    audio.stop_frontend_music();
    start
}

#[allow(clippy::too_many_arguments)]
async fn choose_inner(
    options: &mut Options,
    assets: &mut Assets,
    menu: &mut Menu,
    preferences: &mut crate::preferences::Preferences,
    input: &mut crate::input::Input,
    audio: &mut Audio,
    store: &Store,
    deletion_allowed: bool,
    maps: &[String],
) -> Start {
    menu.frontend = true;
    menu.open(Page::Main, preferences, audio.settings);
    if crate::transition_memory::host_start_chapter().is_none()
        && crate::menu::frontend_music_wanted(menu.frontend, menu.post_game)
    {
        audio.start_frontend_music(assets);
    }
    loop {
        let probe = crate::transition_memory::host_start_chapter();
        let action = if probe.is_some() { Action::Chapters } else {
            menu.run(preferences, audio, assets, store, deletion_allowed, Vec3::ZERO, 0., input).await
        };
        match action {
            Action::Chapters => {
                let current = maps.iter().position(|m| m == "gvillage").unwrap_or(0);
                let choice = if let Some(name) = &probe {
                    let choices = crate::campaign::level_choices(maps);
                    let choice = choices.into_iter().find(|c| &maps[c.map] == name)
                        .expect("host startup chapter choice");
                    crate::menu::ChapterChoice::Begin(choice)
                } else { menu.choose_chapter(
                        maps,
                        current,
                        None,
                        &mut options.difficulty,
                        preferences,
                        audio,
                        assets,
                        input,
                    )
                    .await };
                match choice {
                    crate::menu::ChapterChoice::Begin(choice) => {
                        options.map = maps[choice.map].clone();
                        options.entry = choice.entry.map(str::to_owned);
                        options.new_game = true;
                        return Start::Chapter;
                    }
                    crate::menu::ChapterChoice::Quit => return Start::Quit,
                    crate::menu::ChapterChoice::Back => (),
                }
            }
            Action::NewGame(difficulty) => {
                options.map = "gvillage".into();
                options.entry = None;
                options.difficulty = difficulty;
                options.new_game = true;
                return Start::NewGame;
            }
            Action::Load(slot) => match store.read(slot).and_then(|loaded| {
                loaded.game.level()?;
                Ok(loaded)
            }) {
                Ok(loaded) => return Start::Load(Box::new(loaded)),
                Err(e) => {
                    menu.message = format!("Load failed: {e:#}");
                    // The menu stopped the track when it returned Load; it stays in the front end.
                    audio.start_frontend_music(assets);
                }
            },
            Action::Quit => return Start::Quit,
            Action::Save(_) | Action::Resume | Action::Recover => unreachable!("No game exists at the front end"),
        }
    }
}
